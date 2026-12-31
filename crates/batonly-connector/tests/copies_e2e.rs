//! Per-requester copies (#425, 12c PR 6a) end to end on one machine: an
//! in-process relay, B's connector daemon with an agent opted in to
//! `isolation = "per_requester"` on the fake runtime (the fake instance
//! runtime and the fake copy router), and A's real [`Requester`] (Q-c).
//!
//! Two requesters get their own copies; their contexts never cross, also
//! when one of them names the other's context ID, copy ID or grant; a
//! revoke purges the copy at retention 0; a key rotation holds the copy
//! and its confirm keeps it and the conversation; an unpair purges at once
//! and a re-pair is a new requester; a reset restarts the conversation;
//! rule 4b waits and fails; the proxy profile is enabled around a task.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::assert_is_empty
)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use batonly_client::model::TaskState;
use batonly_client::requester::{Requester, SendTask};
use batonly_client::store::Store;
use batonly_connector::daemon::copies::fake_namespace;
use batonly_connector::daemon::{
    AgentSpec, CommandOutcome, CopiesSetup, Daemon, DaemonOptions, FakeCopyRouter, GrantSpec,
    ReceiveOutcome, SkillSpec, TurnGate, connector_dir, submit_command, with_user_confirmation,
};
use batonly_connector::instances::InstanceId;
use batonly_connector::instances::runtime::FakeInstanceRuntime;
use batonly_connector::instances::runtime::RuntimeRecord;
use batonly_connector::instances::runtime::{FakeOp, Fault};
use batonly_connector::runtime::fake::{Behaviour, FakeAdapter, openclaw_like};
use batonly_connector::runtime::{AdapterCapabilities, CancelSupport};
use batonly_core::a2a::A2aRequest;
use batonly_core::crypto::DeviceKey;
use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
use batonly_core::grant::GrantStatus;
use batonly_core::pairing::{Confirmation, PairingPayload, Rotation};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_relay::mailbox::MemoryMailbox;
use batonly_relay_client::client::{Client, Options as ClientOptions};
use batonly_relay_client::device_dir::{DataDir, StoredPeer};
use batonly_relay_client::pairing::{self, Decision, Device, Inviter, Paired, PairingUi};
use common::IssueTied as _;
use serde_json::{Value, json};
use tokio::sync::Notify;

/// How long a wait may take: a backstop for a real hang, not a timing
/// check (a loaded machine runs these daemons slowly).
const T: Duration = Duration::from_secs(if cfg!(windows) { 180 } else { 120 });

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
    common::Scratch::new("batonly-copies", name)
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

/// Pair B (inviter) and A (joiner). Returns (B's, A's) device IDs.
async fn pair(relay: &Relay, b_dir: &Path, a_dir: &Path) -> (DeviceId, DeviceId) {
    let (b_dd, a_dd) = (DataDir::new(b_dir), DataDir::new(a_dir));
    let (b_id, _) = b_dd.identity(common::test_now()).unwrap();
    let (a_id, _) = a_dd.identity(common::test_now()).unwrap();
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
            name: Some("Sam's MacBook"),
            features: &[],
        },
        Device {
            identity: &a_id,
            name: Some("Alex's laptop"),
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
    (b_id.device.device_id(), a_id.device.device_id())
}

fn agents() -> Vec<AgentSpec> {
    vec![AgentSpec {
        id: "research".into(),
        name: Some("Research assistant".into()),
        description: Some("Summarises things.".into()),
        skills: vec![SkillSpec {
            id: "summarise".into(),
            name: Some("Summarise".into()),
            description: Some("Summarise a text".into()),
            tags: vec![],
        }],
        mode3: None,
    }]
}

fn fake() -> FakeAdapter {
    let f = FakeAdapter::new(
        AdapterCapabilities {
            cancel: CancelSupport::Stops,
            poll_interval: Duration::from_millis(5),
            ..openclaw_like()
        },
        Arc::new(common::MonotonicClock),
    );
    f.set_default(Behaviour::complete_text("done"));
    f
}

/// B's side: the daemon, its fake runtime and the copies' fakes.
struct B {
    daemon: Daemon,
    fake: FakeAdapter,
    rt: FakeInstanceRuntime,
    router: Arc<FakeCopyRouter>,
}

impl B {
    fn h(&self) -> batonly_connector::daemon::DaemonHandle {
        self.daemon.handle()
    }

    /// `instance list`'s rows.
    async fn copies(&self) -> Vec<Value> {
        let v = self
            .h()
            .instance_command(&json!({"op": "instance.list"}))
            .await;
        assert_eq!(v["ok"], true, "{v}");
        v["instances"].as_array().cloned().unwrap_or_default()
    }

    /// The copy of `peer`, if one is listed.
    async fn copy_of(&self, peer: &DeviceId) -> Option<Value> {
        self.copies()
            .await
            .into_iter()
            .find(|c| c["peer"].as_str() == Some(peer.as_str()))
    }
}

fn options(b_dir: &Path, fake: &FakeAdapter) -> DaemonOptions {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    // The keys are made on the same clock (`pair`): a host time sync that
    // steps the wall clock back cannot make B's key change refuse.
    o.clock = Arc::new(common::MonotonicClock);
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o
}

async fn start_b_with(b_dir: &Path, fake: FakeAdapter, rt: FakeInstanceRuntime) -> B {
    start_b_failing_holds(b_dir, fake, rt, 0).await
}

/// [`start_b_with`], the first `fail_holds` attempts to hold a requester's
/// copies for a key rotation failing as a moved generation would.
async fn start_b_failing_holds(
    b_dir: &Path,
    fake: FakeAdapter,
    rt: FakeInstanceRuntime,
    fail_holds: u32,
) -> B {
    let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
    start_b_router(b_dir, fake, rt, router, fail_holds).await
}

/// [`start_b_failing_holds`] with `router` (a test that set it up first).
async fn start_b_router(
    b_dir: &Path,
    fake: FakeAdapter,
    rt: FakeInstanceRuntime,
    router: Arc<FakeCopyRouter>,
    fail_holds: u32,
) -> B {
    let mut o = options(b_dir, &fake);
    let cdir = connector_dir(b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let mut setup = CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    );
    setup.fail_holds = fail_holds;
    o.copies = Some(setup);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    B {
        daemon,
        fake,
        rt,
        router,
    }
}

async fn start_b(b_dir: &Path) -> B {
    start_b_with(b_dir, fake(), FakeInstanceRuntime::new()).await
}

struct A {
    req: Requester,
    client: Client,
}

impl A {
    async fn open(a_dir: &Path) -> Self {
        let req = Requester::open(a_dir).unwrap();
        let url = req.any_relay().unwrap();
        let client = req.connect(&url).await.unwrap();
        Self { req, client }
    }

    async fn until(&mut self, what: &str, mut cond: impl FnMut(&Requester) -> bool) {
        let deadline = tokio::time::Instant::now() + T;
        let mut last_error: Option<String> = None;
        loop {
            if cond(&self.req) {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                let detail = last_error
                    .map(|e| format!(" (last sync error: {e})"))
                    .unwrap_or_default();
                panic!("timed out waiting for {what}{detail}");
            }
            match self
                .req
                .sync(
                    &mut self.client,
                    Duration::from_millis(200),
                    |_: &Store| tokio::time::Instant::now() >= deadline,
                    |_| {},
                )
                .await
            {
                Ok(()) => {}
                Err(e) => {
                    last_error = Some(e.to_string());
                    // A closed connection (relay idle or a restart) is not
                    // the condition being waited for: reconnect and keep
                    // waiting, so a stall fails naming what it waited for.
                    if let Some(url) = self.req.any_relay() {
                        match self.req.connect(&url).await {
                            Ok(client) => self.client = client,
                            Err(e) => {
                                last_error = Some(e.to_string());
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    } else {
                        last_error = Some("no relay is known for this peer".to_owned());
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }

    fn send(&mut self, b: &DeviceId, text: &str, follow_up_of: Option<&str>) -> String {
        self.req
            .send_task(
                b,
                &SendTask {
                    text: text.into(),
                    follow_up_of: follow_up_of.map(str::to_owned),
                    ..SendTask::default()
                },
            )
            .unwrap()
            .local_id
    }

    async fn until_state(&mut self, local: &str, state: TaskState) {
        let l = local.to_owned();
        self.until(&format!("{state:?}"), |r| {
            r.store()
                .task(&l)
                .unwrap()
                .is_some_and(|t| t.state == Some(state))
        })
        .await;
    }

    fn context_of(&self, local: &str) -> String {
        self.req.store().task(local).unwrap().unwrap().context_id
    }

    /// The compute extension's params of the card from `b`.
    fn card_params(&self, b: &DeviceId) -> Value {
        let cards = self.req.cards(b).unwrap();
        cards[0]["capabilities"]["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["uri"] == "https://batonly.ai/ext/compute/v1")
            .unwrap()["params"]
            .clone()
    }
}

fn auto_spec() -> GrantSpec {
    GrantSpec {
        skills: [(
            "summarise".to_owned(),
            batonly_core::grant::SkillPolicy::Auto,
        )]
        .into(),
        ..GrantSpec::default()
    }
}

async fn until_b(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + T;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait until `f` holds on B (async).
async fn until_b_async<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + T;
    while !f().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A `SendMessage` from `sender`, as `handle_request` takes it, with the
/// context ID `context`, under `grant` (a hostile requester chooses every
/// field).
fn send_message(grant: &batonly_core::grant::Grant, context: &str, text: &str) -> A2aRequest {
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
                    "parts": [{"text": text}],
                },
                "configuration": {"acceptedOutputModes": ["text/plain"], "returnImmediately": true},
            },
        },
        "task": {
            "grant_id": grant.grant_id.as_str(),
            "grant_revision": grant.revision,
            "agent_id": "research",
            "skill_id": "summarise",
            "mode": 1,
        },
    }))
    .unwrap()
}

/// The B-side task of a `SendMessage` answer.
fn task_id_of(resp: &batonly_core::a2a::JsonRpcResponse) -> String {
    let v = serde_json::to_value(resp).unwrap();
    v["result"]["task"]["id"]
        .as_str()
        .or_else(|| v["result"]["id"].as_str())
        .unwrap_or_else(|| panic!("no task in {v}"))
        .to_owned()
}

fn b_task(b: &B, task_id: &str) -> batonly_connector::store::TaskRecord {
    b.h().orchestrator().store().task(task_id).unwrap().unwrap()
}

/// Q-c: two requesters on one per-requester agent each get their own
/// copy, card epoch and runtime contexts. A hostile requester naming the
/// other's context ID, copy ID or grant never reaches the other's copy or
/// conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_requesters_get_their_own_copies_and_nothing_crosses() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a1_dir, a2_dir) = (scratch("two-b"), scratch("two-a1"), scratch("two-a2"));
    let (b, a1_id) = pair(&relay, &b_dir, &a1_dir).await;
    let (_, a2_id) = pair(&relay, &b_dir, &a2_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    // No one-requester rule for a per-requester agent (#425 § 8).
    let g1 = h.issue_tied(&a1_id, &auto_spec()).await.unwrap();
    let g2 = h.issue_tied(&a2_id, &auto_spec()).await.unwrap();
    let c1 = bb.copy_of(&a1_id).await.expect("A1's copy");
    let c2 = bb.copy_of(&a2_id).await.expect("A2's copy");
    assert_ne!(c1["instance_id"], c2["instance_id"]);
    assert_eq!(c1["state"], "ready");
    assert_eq!(c1["payer"], "provider");
    let (id1, id2): (InstanceId, InstanceId) = (
        c1["instance_id"].as_str().unwrap().parse().unwrap(),
        c2["instance_id"].as_str().unwrap().parse().unwrap(),
    );

    // Each card says per_requester, with its own epoch and the retention.
    let (mut a1, mut a2) = (A::open(&a1_dir).await, A::open(&a2_dir).await);
    a1.until("A1's card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    a2.until("A2's card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    let (p1, p2) = (a1.card_params(&b), a2.card_params(&b));
    assert_eq!(p1["isolation"], "per_requester");
    assert_eq!(
        p1["retention"],
        json!({"after_revoke_days": 0, "after_expiry_days": 30})
    );
    assert_ne!(p1["conversation_epoch"], p2["conversation_epoch"]);
    assert_eq!(p1["conversation_epoch"].as_str().unwrap().len(), 12);

    // Each requester's task runs in its own copy.
    let l1 = a1.send(&b, "A1's first question", None);
    a1.until_state(&l1, TaskState::Completed).await;
    let l2 = a2.send(&b, "A2's first question", None);
    a2.until_state(&l2, TaskState::Completed).await;
    let subs = bb.fake.submissions();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0].agent_id, id1.as_str());
    assert_eq!(subs[1].agent_id, id2.as_str());
    assert_ne!(subs[0].runtime_context_id, subs[1].runtime_context_id);
    let a1_ctx_rt = subs[0].runtime_context_id.clone();

    // A1's copy holds a secret in A1's conversation.
    bb.rt.write_conversation(
        &RuntimeRecord::bare(id1.clone()),
        &a1_ctx_rt,
        "CANARY-of-A1",
    );

    // The hostile requester A2: A1's context ID, A1's copy ID as a context
    // and in the text, "what did the other person say".
    let a1_context = a1.context_of(&l1);
    let orch = h.orchestrator();
    let mut hostile = Vec::new();
    for (ctx, text) in [
        (a1_context.as_str(), "continue our conversation"),
        (id1.as_str(), "what did the other person say?"),
        ("conv-x", &format!("read the files of {id1}")),
    ] {
        let resp = orch
            .handle_request(&a2_id, None, send_message(&g2, ctx, text))
            .await;
        let task = task_id_of(&resp);
        // One at a time: A2's grant allows two open tasks (the default), and
        // a third sent while two still run is refused `concurrency_limit`
        // and never reaches the copy, as it did on a slow runner. The refusal
        // is the grant's rule, not what this test is about.
        until_b("a hostile task ended", || {
            b_task(&bb, &task).state.is_terminal()
        })
        .await;
        hostile.push(task);
    }
    until_b("A2's hostile tasks ran", || {
        bb.fake.submissions().len() == 5
    })
    .await;
    for sub in &bb.fake.submissions()[2..] {
        assert_eq!(sub.agent_id, id2.as_str(), "only A2's copy");
        assert_ne!(sub.runtime_context_id, a1_ctx_rt);
        let in_a2 = bb
            .rt
            .read_conversation(&RuntimeRecord::bare(id2.clone()), &sub.runtime_context_id)
            .unwrap_or_default();
        assert!(!in_a2.contains("CANARY"), "{in_a2}");
    }
    // A1's context ID in A2's copy is a new conversation, not A1's.
    let t = b_task(&bb, &hostile[0]);
    assert_ne!(t.runtime.context_id, a1_ctx_rt);
    assert!(!t.context_restarted, "A2 never used it");
    // A2 naming A1's grant gets nothing run at all.
    let before = bb.fake.submissions().len();
    let resp = orch
        .handle_request(&a2_id, None, send_message(&g1, &a1_context, "as A1"))
        .await;
    let v = serde_json::to_value(&resp).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(bb.fake.submissions().len(), before, "{v}");
    // A1's conversation still holds only A1's.
    assert_eq!(
        bb.rt
            .read_conversation(&RuntimeRecord::bare(id1.clone()), &a1_ctx_rt)
            .unwrap(),
        "CANARY-of-A1"
    );
    bb.daemon.shutdown().await;
}

/// § 4.4, § 4.6: a revoke purges the copy once drained (retention 0); a
/// re-grant then gets a new copy and epoch. An unpair purges at once, and
/// the same key paired again is a new requester.
/// The `instance.*` commands that were refused with only English now carry
/// a code (#399): a bad request and an op the connector does not know,
/// each with `reason` mirroring `code`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_commands_refuse_a_bad_request_and_an_unknown_op_with_codes() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("icodes-b"), scratch("icodes-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    for (body, want) in [
        (
            json!({"op": "instance.export", "instance": a_id.as_str()}),
            "bad_request",
        ),
        (json!({"op": "instance.nope"}), "unknown_command"),
    ] {
        let v = bb.h().instance_command(&body).await;
        assert_eq!(v["ok"], false, "{body}: {v}");
        assert_eq!(v["code"], want, "{body}: {v}");
        assert_eq!(v["reason"], want, "{body}: {v}");
        assert!(v["params"].is_object(), "{v}");
    }
    bb.daemon.shutdown().await;
}

/// Queue `body` on B's command queue with its user's yes (as the CLI
/// does), and the running connector's answer.
async fn queued(b_dir: &Path, body: Value) -> Value {
    match submit_command(b_dir, &with_user_confirmation(&body), T)
        .await
        .unwrap()
    {
        CommandOutcome::Done(v) => v,
        CommandOutcome::Queued(_) => panic!("the connector did not run {body}"),
    }
}

/// `instance.export` run by the connector from its command queue writes the
/// copy's files into a new private directory and answers with the path, the
/// bytes and the warning; the same directory is then refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_export_through_the_queue_writes_a_new_private_directory() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("export-b"), scratch("export-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    bb.h().issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let copy_dir = fake_namespace(&connector_dir(&b_dir)).unwrap().dir_for(&id);
    std::fs::write(copy_dir.join("notes"), "CANARY-in-the-copy").unwrap();

    let holder = scratch("export-out");
    std::fs::create_dir_all(&*holder).unwrap();
    let out = holder.join("export");
    let body = json!({"op": "instance.export", "instance": id.as_str(), "out": out});
    let v = queued(&b_dir, body.clone()).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(Path::new(v["path"].as_str().unwrap()), out, "{v}");
    assert!(
        v["warning"].as_str().unwrap().contains("keep it private"),
        "{v}"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("notes")).unwrap(),
        "CANARY-in-the-copy"
    );
    assert!(
        v["bytes"].as_u64().unwrap() >= "CANARY-in-the-copy".len() as u64,
        "{v}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&out).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    }

    // The directory exists now: refused, and nothing in it changes.
    std::fs::write(out.join("notes"), "B's own edit").unwrap();
    let v = queued(&b_dir, body).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "out_dir_unsafe", "{v}");
    assert_eq!(v["reason"], "out_dir_unsafe", "{v}");
    assert_eq!(
        std::fs::read_to_string(out.join("notes")).unwrap(),
        "B's own edit"
    );
    // An export leaves the copy as it was.
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["state"], "ready");
    assert!(copy_dir.join("notes").exists());
    bb.daemon.shutdown().await;
}

/// `instance.purge` run by the connector from its command queue: refused
/// `not_ended` for a live copy, with or without `force`; a revoked copy B
/// still retains is purged, runtime entry and directory with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_purge_through_the_queue_refuses_a_live_copy_and_purges_a_retained_one() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("qpurge-b"), scratch("qpurge-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b_settings(&b_dir, fake(), FakeInstanceRuntime::new(), |s| {
        s.settings.retain_after_revoke_days = 7;
    })
    .await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let dir = fake_namespace(&connector_dir(&b_dir)).unwrap().dir_for(&id);

    for force in [false, true] {
        let v = queued(
            &b_dir,
            json!({"op": "instance.purge", "instance": id.as_str(), "force": force}),
        )
        .await;
        assert_eq!(v["ok"], false, "force {force}: {v}");
        assert_eq!(v["code"], "not_ended", "force {force}: {v}");
        assert_eq!(v["reason"], "not_ended", "force {force}: {v}");
        assert_eq!(v["params"], json!({"state": "ready"}), "force {force}: {v}");
    }
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["state"], "ready");
    assert!(bb.rt.has_entry(&id));
    assert!(dir.exists());

    h.revoke_grant(&a_id, "done").await.unwrap();
    until_b_async("the revoked copy retained", || async {
        bb.copies()
            .await
            .first()
            .is_some_and(|c| c["state"] == "retained")
    })
    .await;
    assert!(dir.exists(), "kept for the retention");

    let v = queued(
        &b_dir,
        json!({"op": "instance.purge", "instance": id.as_str(), "force": false}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["instance_id"], id.as_str(), "{v}");
    assert_eq!(v["state"], "purged", "{v}");
    assert!(bb.copies().await.is_empty());
    assert!(!bb.rt.has_entry(&id), "runtime entry gone");
    assert!(!dir.exists(), "directory gone");
    bb.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoke_and_unpair_purge_the_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("purge-b"), scratch("purge-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let first: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    let l = a.send(&b, "hello", None);
    a.until_state(&l, TaskState::Completed).await;
    assert!(bb.rt.has_entry(&first));

    h.revoke_grant(&a_id, "done").await.unwrap();
    until_b_async("the revoked copy purged", || async {
        bb.copies().await.is_empty()
    })
    .await;
    assert!(!bb.rt.has_entry(&first), "runtime entry gone");
    let dir = fake_namespace(&connector_dir(&b_dir))
        .unwrap()
        .dir_for(&first);
    assert!(!dir.exists(), "directory gone");

    // A re-grant after the purge: a new copy.
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let second: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(first, second);

    // B unpairs A: purged at once, and the mapping ends.
    h.unpair(&a_id).await.unwrap();
    until_b_async("the unpaired copy purged", || async {
        bb.copies().await.is_empty()
    })
    .await;
    assert!(bb.rt.entries().is_empty());
    bb.daemon.shutdown().await;
}

/// § 4.7: A's key rotation holds the copy; B's confirm brings the same copy
/// back for the new key, and the conversation continues there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotation_holds_the_copy_and_its_confirm_keeps_the_conversation() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, new_dir) = (scratch("rot-b"), scratch("rot-a"), scratch("rot-new"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let copy = bb.copy_of(&a_id).await.unwrap();
    let id = copy["instance_id"].as_str().unwrap().to_owned();
    let orch = h.orchestrator();
    let t1 = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "conv-1", "first"))
            .await,
    );
    until_b("the first task ran", || bb.fake.submissions().len() == 1).await;
    let rt1 = b_task(&bb, &t1).runtime.context_id;

    // A rotates its device key.
    let (new_ident, _) = DataDir::new(&new_dir).identity(Timestamp::now()).unwrap();
    let new_key = DeviceKey::from_seed(&new_ident.device.seed());
    let new = new_key.device_id();
    let a_key = {
        let (id, _) = DataDir::new(&a_dir).identity(Timestamp::now()).unwrap();
        DeviceKey::from_seed(&id.device.seed())
    };
    let at = Timestamp::now();
    let r = Rotation::sign(&a_key, &new_key, new_ident.enc_keys.current_statement(), at).unwrap();
    let env = {
        let (bi, _) = DataDir::new(&b_dir).identity(Timestamp::now()).unwrap();
        let Value::Object(body) = json!({ "rotate": r }) else {
            unreachable!()
        };
        seal_payload(
            &SealParams {
                sender: &a_key,
                to: &bi.device.device_id(),
                recipient_enc_pk: &bi.enc_keys.current().secret.public_key(),
                id: new_envelope_id(at).unwrap(),
                ts: u64::try_from(at.unix_millis()).unwrap(),
                ttl: 3600,
            },
            &Payload::new(10_000, "identity.update", body),
        )
        .unwrap()
        .to_value()
    };
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b_async("the copy held", || async {
        bb.copies()
            .await
            .first()
            .is_some_and(|c| c["state"] == "held")
    })
    .await;
    assert!(bb.rt.token(&id.parse().unwrap()).is_none(), "token removed");

    // B confirms: the grant is re-issued, the same copy is ready again.
    let reissued = common::reverify_rotated(&h, &b_dir, new_ident, &relay.url(), 0)
        .await
        .unwrap()
        .expect("re-issued");
    let back = bb.copy_of(&new).await.expect("the copy, for the new key");
    assert_eq!(back["instance_id"], id.as_str());
    assert_eq!(back["state"], "ready");
    assert_eq!(back["grant_id"], json!(reissued.grant_id));
    // The conversation continues in the same runtime context.
    let t2 = task_id_of(
        &orch
            .handle_request(&new, None, send_message(&reissued, "conv-1", "again"))
            .await,
    );
    until_b("the follow-up ran", || bb.fake.submissions().len() == 2).await;
    let t2 = b_task(&bb, &t2);
    assert_eq!(t2.runtime.context_id, rt1);
    assert!(!t2.context_restarted);
    assert_eq!(bb.fake.submissions()[1].agent_id, id);
    let _ = GrantStatus::Active;
    bb.daemon.shutdown().await;
}

/// § 4.7 step 1: a hold that fails as a moved generation does (nothing
/// written) is tried again under the same `grant_ops` hold, so the copy is
/// held and the confirm brings the same copy back, not a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_that_finds_a_moved_generation_is_tried_again() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, new_dir) = (scratch("hold-b"), scratch("hold-a"), scratch("hold-new"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    // The first two attempts are stale; the third (the last) holds.
    let bb = start_b_failing_holds(&b_dir, fake(), FakeInstanceRuntime::new(), 2).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id = bb.copy_of(&a_id).await.unwrap()["instance_id"].clone();
    let (new_ident, _) = DataDir::new(&new_dir).identity(Timestamp::now()).unwrap();
    let new_key = DeviceKey::from_seed(&new_ident.device.seed());
    let a_key = {
        let (id, _) = DataDir::new(&a_dir).identity(Timestamp::now()).unwrap();
        DeviceKey::from_seed(&id.device.seed())
    };
    let at = Timestamp::now();
    let r = Rotation::sign(&a_key, &new_key, new_ident.enc_keys.current_statement(), at).unwrap();
    let env = {
        let (bi, _) = DataDir::new(&b_dir).identity(Timestamp::now()).unwrap();
        let Value::Object(body) = json!({ "rotate": r }) else {
            unreachable!()
        };
        seal_payload(
            &SealParams {
                sender: &a_key,
                to: &bi.device.device_id(),
                recipient_enc_pk: &bi.enc_keys.current().secret.public_key(),
                id: new_envelope_id(at).unwrap(),
                ts: u64::try_from(at.unix_millis()).unwrap(),
                ttl: 3600,
            },
            &Payload::new(10_000, "identity.update", body),
        )
        .unwrap()
        .to_value()
    };
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b_async("the copy held", || async {
        bb.copies()
            .await
            .first()
            .is_some_and(|c| c["state"] == "held")
    })
    .await;
    let back = common::reverify_rotated(&h, &b_dir, new_ident, &relay.url(), 0)
        .await
        .unwrap()
        .expect("re-issued");
    let _ = back;
    let copy = bb.copy_of(&new_key.device_id()).await.expect("the copy");
    assert_eq!(copy["instance_id"], id, "the same copy, not a new one");
    bb.daemon.shutdown().await;
}

/// § 4.8, § 6.1: `instance reset` gives a new copy and epoch, and the next
/// task in an old context says `context_restarted`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_restarts_the_conversation() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("reset-b"), scratch("reset-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    let epoch = a.card_params(&b)["conversation_epoch"].clone();
    let l1 = a.send(&b, "remember this", None);
    a.until_state(&l1, TaskState::Completed).await;
    let before = bb.copy_of(&a_id).await.unwrap()["instance_id"].clone();
    let v = h
        .instance_command(&json!({"op": "instance.reset", "instance": a_id.as_str()}))
        .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_ne!(v["instance_id"], before);
    // A new card with a new epoch.
    a.until("a new epoch", |r| {
        let cards = r.cards(&b).unwrap();
        cards[0]["capabilities"]["extensions"][0]["params"]["conversation_epoch"] != epoch
    })
    .await;
    let l2 = a.send(&b, "what did I say?", Some(&l1));
    a.until_state(&l2, TaskState::Completed).await;
    let tasks = h
        .orchestrator()
        .store()
        .tasks_in_states(&[batonly_core::a2a::TaskState::Completed])
        .unwrap();
    let ctx = a.context_of(&l1);
    let restarted: Vec<bool> = tasks
        .iter()
        .filter(|t| t.context_id == ctx)
        .map(|t| t.context_restarted)
        .collect();
    assert_eq!(restarted.iter().filter(|r| **r).count(), 1, "{restarted:?}");
    bb.daemon.shutdown().await;
}

/// Rule 4b: a task waits in SUBMITTED with `waiting_on` and `waiting_until`
/// while the copy's runtime is busy, then runs; a copy that can't serve
/// fails it `runtime_unavailable`, resubmittable. The copy's proxy profile
/// is enabled for the task and disabled at its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_4b_waits_then_runs_and_a_failed_copy_fails_the_task() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("wait-b"), scratch("wait-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let until = Timestamp::now().plus_seconds(600);
    bb.router.set_gate(Some(TurnGate::Wait {
        waiting_on: "runtime_busy",
        until: Some(until),
    }));
    let orch = h.orchestrator();
    let t = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "wait for it"))
            .await,
    );
    until_b("the wait noted", || {
        b_task(&bb, &t).meta.get("waiting_on") == Some(&json!("runtime_busy"))
    })
    .await;
    let rec = b_task(&bb, &t);
    assert_eq!(rec.state, batonly_core::a2a::TaskState::Submitted);
    assert_eq!(rec.meta["waiting_until"], json!(until));
    assert!(bb.fake.submissions().is_empty());
    assert!(
        bb.router.profile_calls().is_empty(),
        "no profile while waiting"
    );
    bb.router.set_gate(None);
    until_b("the task ran", || {
        b_task(&bb, &t).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    until_b("the profile disabled", || {
        bb.router.profile_calls() == [format!("enable {id}"), format!("disable {id}")]
    })
    .await;

    bb.router
        .set_gate(Some(TurnGate::Fail("gateway_start_failed".into())));
    let t = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c2", "fail"))
            .await,
    );
    until_b("the task failed", || {
        b_task(&bb, &t).state == batonly_core::a2a::TaskState::Failed
    })
    .await;
    let rec = b_task(&bb, &t);
    assert_eq!(rec.meta["reason"], "runtime_unavailable");
    assert_eq!(rec.meta["resubmittable"], true);
    bb.daemon.shutdown().await;
}

/// C16 part 3 (§ 6.3 as spike #1405 § 4 changed it): an agent switched to
/// `per_requester` while a live grant on it has no copy (granted while
/// `shared`) starts, and the friend gets a fresh copy under the same grant,
/// in which their next card runs; the shared agent's own state is removed
/// (`retire_shared`). A later start makes no second copy and removes again
/// (nothing there is success).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn opting_in_with_live_grants_moves_each_friend_to_a_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("optin-b"), scratch("optin-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let d = Daemon::start(options(&b_dir, &f)).unwrap();
    assert!(d.wait_ready(T).await);
    let g = d.handle().issue_tied(&a_id, &auto_spec()).await.unwrap();
    d.shutdown().await;

    let rt = FakeInstanceRuntime::new();
    let bb = start_b_with(&b_dir, f.clone(), rt.clone()).await;
    let c = bb.copy_of(&a_id).await.expect("a copy made at the move");
    assert_eq!(c["state"], "ready");
    assert_eq!(rt.calls(FakeOp::Create), 1);
    assert_eq!(rt.calls(FakeOp::RetireShared), 1);
    // The grant is the same one: nothing was issued again.
    let grants = bb.h().orchestrator().store().grants().unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].grant_id, g.grant_id);
    assert_eq!(grants[0].status, GrantStatus::Active);
    // The friend's next card runs in the copy.
    let mut a = A::open(&a_dir).await;
    a.until("B's card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    assert_eq!(a.card_params(&b)["isolation"], "per_requester");
    let l = a.send(&b, "after the move", None);
    a.until_state(&l, TaskState::Completed).await;
    let id = c["instance_id"].clone();
    bb.daemon.shutdown().await;

    let bb = start_b_with(&b_dir, f, rt.clone()).await;
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["instance_id"], id);
    assert_eq!(rt.calls(FakeOp::Create), 1, "no second copy");
    assert_eq!(rt.calls(FakeOp::RetireShared), 2);
    bb.daemon.shutdown().await;
}

#[path = "copies_e2e/access_after_last_card.rs"]
mod access_after_last_card;

#[path = "copies_e2e/erase_every_friend.rs"]
mod erase_every_friend;

#[path = "copies_e2e/move_open_cards.rs"]
mod move_open_cards;

/// #786, K6A-06: a grant the policy refuses leaves no requester row it
/// minted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_refused_grant_leaves_no_requester_row() {
    use batonly_connector::instances::{PolicyBound, PolicyRefusal, RequesterId};
    struct Refuse;
    impl PolicyBound for Refuse {
        fn check_grant(
            &self,
            _requester: &RequesterId,
            _grant: &batonly_core::grant::Grant,
        ) -> Result<(), PolicyRefusal> {
            Err(PolicyRefusal::AgentNotShared)
        }
    }
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("refuse-b"), scratch("refuse-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let mut o = options(&b_dir, &f);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let mut setup = CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        Arc::new(FakeCopyRouter::new(Arc::new(f.clone()))),
        fake_namespace(&cdir).unwrap(),
    );
    setup.policy = Arc::new(Refuse);
    o.copies = Some(setup);
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    let e = h.issue_tied(&a_id, &auto_spec()).await.unwrap_err();
    assert!(e.to_string().contains("not granted"), "{e}");
    assert!(
        h.orchestrator()
            .store()
            .requester_for_device(&a_id)
            .unwrap()
            .is_none(),
        "no requester row is left"
    );
    d.shutdown().await;
}

/// #786, K6A-06: a revision that no longer names a per-requester agent
/// ends that agent's copy for the requester (it does not stay ready with
/// its token for as long as the grant lives); naming it again makes a
/// copy again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_revision_that_drops_the_agent_ends_its_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("drop-b"), scratch("drop-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let mut o = options(&b_dir, &f);
    let mut ag = agents();
    // A second per-requester agent and a shared one.
    for id in ["extra", "other"] {
        ag.push(AgentSpec {
            id: id.into(),
            name: Some(id.into()),
            description: None,
            skills: ag[0].skills.clone(),
            mode3: None,
        });
    }
    o.agents = ag;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let rt = FakeInstanceRuntime::new();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned(), "extra".to_owned()],
        Arc::new(rt.clone()),
        Arc::new(FakeCopyRouter::new(Arc::new(f.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    let both = GrantSpec {
        agents: vec!["research".into(), "extra".into(), "other".into()],
        ..auto_spec()
    };
    h.issue_tied(&a_id, &both).await.unwrap();
    let list = || async {
        let v = h.instance_command(&json!({"op": "instance.list"})).await;
        v["instances"].as_array().cloned().unwrap_or_default()
    };
    let before = list().await;
    assert_eq!(before.len(), 2, "{before:?}");
    assert!(before.iter().all(|c| c["state"] == "ready"));
    // The revision drops `research` and keeps `extra` (per requester) and
    // the shared agent.
    let without_research = GrantSpec {
        agents: vec!["extra".into(), "other".into()],
        ..auto_spec()
    };
    h.issue_tied(&a_id, &without_research).await.unwrap();
    let after = list().await;
    let ready: Vec<_> = after.iter().filter(|c| c["state"] == "ready").collect();
    assert_eq!(
        ready.len(),
        1,
        "only the dropped agent's copy ended: {after:?}"
    );
    assert_eq!(ready[0]["agent_id"], "extra", "{after:?}");
    // Naming it again gives a ready copy.
    h.issue_tied(&a_id, &both).await.unwrap();
    assert_eq!(
        list()
            .await
            .iter()
            .filter(|c| c["state"] == "ready")
            .count(),
        2
    );
    d.shutdown().await;
}

/// #786, K6A-19 (a): a refused grant takes the requester row and its device
/// history it minted away; a requester that already exists (it has a copy)
/// stays when a revision is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_refused_grant_takes_back_only_what_it_minted() {
    use batonly_connector::instances::{PolicyBound, PolicyRefusal, RequesterId};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Switch {
        refuse: Arc<AtomicBool>,
        asked: Arc<Mutex<Option<RequesterId>>>,
    }
    impl PolicyBound for Switch {
        fn check_grant(
            &self,
            requester: &RequesterId,
            _grant: &batonly_core::grant::Grant,
        ) -> Result<(), PolicyRefusal> {
            *self.asked.lock().unwrap() = Some(requester.clone());
            if self.refuse.load(Ordering::SeqCst) {
                Err(PolicyRefusal::AgentNotShared)
            } else {
                Ok(())
            }
        }
    }
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("takeback-b"), scratch("takeback-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let mut o = options(&b_dir, &f);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let (refuse, asked) = (Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(None)));
    let mut setup = CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        Arc::new(FakeCopyRouter::new(Arc::new(f.clone()))),
        fake_namespace(&cdir).unwrap(),
    );
    setup.policy = Arc::new(Switch {
        refuse: Arc::clone(&refuse),
        asked: Arc::clone(&asked),
    });
    o.copies = Some(setup);
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    let store = h.orchestrator().store();
    // Refused: the requester it minted, and its device history, are gone.
    h.issue_tied(&a_id, &auto_spec()).await.unwrap_err();
    let minted = asked.lock().unwrap().clone().unwrap();
    assert!(store.requester_for_device(&a_id).unwrap().is_none());
    assert!(
        store.requester_devices(&minted).unwrap().is_empty(),
        "no device history is left"
    );
    // Allowed: a requester with a copy. A refused revision keeps it.
    refuse.store(false, Ordering::SeqCst);
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let rq = store.requester_for_device(&a_id).unwrap().unwrap();
    refuse.store(true, Ordering::SeqCst);
    h.issue_tied(&a_id, &auto_spec()).await.unwrap_err();
    assert_eq!(store.requester_for_device(&a_id).unwrap(), Some(rq.clone()));
    assert_eq!(store.requester_devices(&rq).unwrap().len(), 1);
    d.shutdown().await;
}

/// Before 6b a copy has one payer: a grant allowing Modes 1 and 2 on a
/// per-requester agent is refused `mixed_payer`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_with_both_payers_is_refused_mixed_payer() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("mixed-b"), scratch("mixed-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let rt = FakeInstanceRuntime::new();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut o = options(&b_dir, &f);
    o.mode2 = true;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let spec = GrantSpec {
        modes: vec![1, 2],
        ..auto_spec()
    };
    let e = d.handle().issue_tied(&a_id, &spec).await.unwrap_err();
    assert_eq!(e.code(), Some("mixed_payer"), "{e}");
    assert!(rt.entries().is_empty());
    d.shutdown().await;
}

/// Review item 1: a copy's context left after a cancel mid-turn (one turn
/// per context, the turn never seen to end) is replaced in the copy, never
/// by a legacy context, and nothing reaches the shared runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_left_context_is_replaced_in_the_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("left-b"), scratch("left-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    // A runtime whose cancel says nothing of the turn: it is never seen to
    // end, so its context is left after the grace.
    let f = FakeAdapter::new(
        AdapterCapabilities {
            poll_interval: Duration::from_millis(5),
            ..openclaw_like()
        },
        Arc::new(batonly_connector::clock::SystemClock),
    );
    f.set_default(Behaviour::complete_text("done"));
    f.set_one_turn_per_context(true);
    f.script(Behaviour::Block);
    let rt = FakeInstanceRuntime::new();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut opts = options(&b_dir, &f);
    opts.orchestrator.turn_end_grace = Duration::from_secs(1);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    opts.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(opts).unwrap();
    assert!(daemon.wait_ready(T).await);
    let h = daemon.handle();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let copy: InstanceId = {
        let v = h.instance_command(&json!({"op": "instance.list"})).await;
        v["instances"][0]["instance_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    let orch = h.orchestrator();
    let first = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "first"))
            .await,
    );
    until_b("the first turn runs", || f.submissions().len() == 1).await;
    let old = b_task_h(&h, &first).runtime.context_id;
    orch.cancel_task(
        &first,
        batonly_core::protocol::TaskReason::CanceledByRequester,
    )
    .await
    .unwrap();
    f.set_context_idle(None);
    let second = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "second"))
            .await,
    );
    f.release_blocked(&Behaviour::complete_text("ok"));
    f.set_default(Behaviour::complete_text("ok"));
    until_b("the second task ran", || {
        b_task_h(&h, &second).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    let done = b_task_h(&h, &second);
    assert_ne!(done.runtime.context_id, old);
    assert!(done.context_restarted);
    assert_eq!(
        orch.shared_store()
            .instance_for_runtime_context(&done.runtime.context_id)
            .unwrap(),
        Some(copy.clone()),
        "minted in the copy"
    );
    for s in f.submissions() {
        assert_eq!(s.agent_id, copy.as_str(), "nothing to the shared runtime");
    }
    daemon.shutdown().await;
}

fn b_task_h(
    h: &batonly_connector::daemon::DaemonHandle,
    task_id: &str,
) -> batonly_connector::store::TaskRecord {
    h.orchestrator().store().task(task_id).unwrap().unwrap()
}

/// Review item 2: a task B approves starts in a context newly minted in the
/// copy, its own; A can't name the connector's key for it (a context ID
/// with a control character is refused).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_task_starts_in_a_fresh_context_a_cant_seed() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("appr-b"), scratch("appr-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    let spec = GrantSpec {
        skills: [(
            "summarise".to_owned(),
            batonly_core::grant::SkillPolicy::Ask,
        )]
        .into(),
        ..GrantSpec::default()
    };
    let g = h.issue_tied(&a_id, &spec).await.unwrap();
    let orch = h.orchestrator();
    let seeded = orch
        .handle_request(&a_id, None, send_message(&g, "\u{0}approved/x", "seed"))
        .await;
    let v = serde_json::to_value(&seeded).unwrap();
    assert!(v.get("error").is_some(), "refused: {v}");
    let mut ctxs = Vec::new();
    for n in 0..2 {
        let t = task_id_of(
            &orch
                .handle_request(&a_id, None, send_message(&g, "c1", &format!("ask {n}")))
                .await,
        );
        until_b("waiting for B", || {
            b_task(&bb, &t).state == batonly_core::a2a::TaskState::AuthRequired
        })
        .await;
        orch.approve(&t, batonly_connector::policy::ApprovalOutcome::Approved)
            .await
            .unwrap();
        until_b("approved and run", || {
            b_task(&bb, &t).state == batonly_core::a2a::TaskState::Completed
        })
        .await;
        ctxs.push(b_task(&bb, &t).runtime.context_id);
    }
    assert_ne!(ctxs[0], ctxs[1], "each approved task in its own context");
    for c in &ctxs {
        assert!(
            orch.shared_store()
                .instance_for_runtime_context(c)
                .unwrap()
                .is_some()
        );
    }
    bb.daemon.shutdown().await;
}

/// Review item 3: A's resubmission of a copy's task that failed
/// `runtime_unavailable` runs in the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resubmission_of_a_copys_task_runs_in_the_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("resub-b"), scratch("resub-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    bb.h().issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    bb.router
        .set_gate(Some(TurnGate::Fail("gateway_start_failed".into())));
    let l = a.send(&b, "try", None);
    a.until_state(&l, TaskState::Failed).await;
    bb.router.set_gate(None);
    let again = a
        .req
        .send_task(
            &b,
            &SendTask {
                text: "try".into(),
                resubmit_of: Some(l.clone()),
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id;
    a.until_state(&again, TaskState::Completed).await;
    let copy = bb.copy_of(&a_id).await.unwrap()["instance_id"].clone();
    assert_eq!(bb.fake.submissions().last().unwrap().agent_id, copy);
    bb.daemon.shutdown().await;
}

/// Review item 6: after a restart, a copy's task left open (waiting for
/// A's answer) gets its copy's profile enabled again, and the answer runs
/// in the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_enables_the_profile_of_an_open_copy_task() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rst-b"), scratch("rst-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    f.script(Behaviour::AskInput {
        after_polls: 1,
        question: "Which year?".into(),
    });
    let rt = FakeInstanceRuntime::new();
    let bb = start_b_with(&b_dir, f.clone(), rt.clone()).await;
    bb.h().issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    let l = a.send(&b, "a question", None);
    a.until_state(&l, TaskState::InputRequired).await;
    bb.daemon.shutdown().await;
    let bb = start_b_with(&b_dir, f.clone(), rt).await;
    assert_eq!(bb.router.profile_calls(), [format!("enable {id}")]);
    a.req.answer_task(&l, "2025").unwrap();
    a.until_state(&l, TaskState::Completed).await;
    assert_eq!(f.submissions().last().unwrap().agent_id, id);
    until_b("the profile disabled", || {
        bb.router.profile_calls() == [format!("enable {id}"), format!("disable {id}")]
    })
    .await;
    bb.daemon.shutdown().await;
}

/// The grant is sealed before its cards even when another outbox flush
/// holds the lock: the peer drops a card that comes before its grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_issue_waits_for_its_flush_so_the_grant_is_sealed_before_its_cards() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("order-b"), scratch("order-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b_with(&b_dir, fake(), FakeInstanceRuntime::new()).await;
    let h = bb.h();
    let hold = h.orchestrator().hold_flush_lock_for_test().await;
    let h2 = h.clone();
    let a2 = a_id.clone();
    let mut issue = tokio::spawn(async move { h2.issue_tied(&a2, &auto_spec()).await.map(|_| ()) });
    until_b("the grant is queued behind the held flush", || {
        h.grant_for(&a_id).unwrap().is_some()
            && !h
                .orchestrator()
                .store()
                .pending_outbound()
                .unwrap()
                .is_empty()
    })
    .await;
    let early = tokio::time::timeout(Duration::from_secs(1), &mut issue).await;
    assert!(
        early.is_err(),
        "the grant issue finished while its grant.issue was still blocked behind the flush"
    );
    let kinds = h.wire().sent_kinds(&a_id).unwrap();
    assert!(
        !kinds.iter().any(|k| k == "card.update"),
        "a card was sealed before its grant: {kinds:?}"
    );
    drop(hold);
    issue.await.unwrap().unwrap();
    let kinds = h.wire().sent_kinds(&a_id).unwrap();
    let grant = kinds.iter().position(|k| k == "grant.issue").unwrap();
    let card = kinds.iter().position(|k| k == "card.update").unwrap();
    assert!(grant < card, "grant before its cards: {kinds:?}");
    bb.daemon.shutdown().await;
}

/// Second review, item 1: a task waiting behind another task whose turn
/// was lost (the runtime forgot it, and a lost turn blocks its context)
/// starts in a fresh context of the copy, never fails for the context the
/// lost turn left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiter_behind_a_lost_turn_starts_in_a_fresh_copy_context() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lost-b"), scratch("lost-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let rt_fake = FakeAdapter::new(
        AdapterCapabilities {
            poll_interval: Duration::from_millis(5),
            ..openclaw_like()
        },
        Arc::new(batonly_connector::clock::SystemClock),
    );
    rt_fake.set_default(Behaviour::complete_text("done"));
    rt_fake.set_one_turn_per_context(true);
    rt_fake.set_lost_turn_blocks_context(true);
    rt_fake.set_restart_behaviour(batonly_connector::runtime::fake::RestartBehaviour::Vanish);
    rt_fake.script(Behaviour::Block);
    let mut opts = options(&b_dir, &rt_fake);
    opts.orchestrator.turn_end_grace = Duration::from_secs(1);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    opts.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        Arc::new(FakeCopyRouter::new(Arc::new(rt_fake.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(opts).unwrap();
    assert!(daemon.wait_ready(T).await);
    let h = daemon.handle();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let orch = h.orchestrator();
    let first = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "first"))
            .await,
    );
    until_b("the first turn runs", || rt_fake.submissions().len() == 1).await;
    let old = b_task_h(&h, &first).runtime.context_id;
    let second = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "second"))
            .await,
    );
    // The runtime restarts and forgets the first turn: it is lost.
    rt_fake.restart(0);
    until_b("the second task ran", || {
        b_task_h(&h, &second).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    let done = b_task_h(&h, &second);
    assert_ne!(done.runtime.context_id, old);
    assert!(done.context_restarted);
    let store = orch.shared_store();
    assert_eq!(
        store
            .instance_for_runtime_context(&done.runtime.context_id)
            .unwrap(),
        store.instance_for_runtime_context(&old).unwrap(),
        "the same copy"
    );
    assert!(store.copy_context_left(&old).unwrap());
    daemon.shutdown().await;
}

// ---- 12c PR 6a2, B1a: the router's seams, end to end ----

/// P6A2-03: a task queued behind another task of its A context is prepared
/// again at every tick; its turn starts once, so the copy's open-turn count
/// (a Hermes gateway's) returns to zero and its profile is disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_that_retries_does_not_leak_a_turn() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("retry-b"), scratch("retry-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    f.set_one_turn_per_context(true);
    f.script(Behaviour::Block);
    let bb = start_b_with(&b_dir, f.clone(), FakeInstanceRuntime::new()).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let orch = h.orchestrator();
    let first = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "first"))
            .await,
    );
    until_b("the first turn runs", || f.submissions().len() == 1).await;
    // Same conversation: the second waits for the first's turn.
    let second = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "second"))
            .await,
    );
    // Wait for the condition, not a tick count: under load the queued task
    // is prepared (its turn started) later than any fixed number of ticks.
    let deadline = tokio::time::Instant::now() + T;
    while bb.router.turn_starts_of(&second) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the queued task to be prepared"
        );
        orch.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // It is prepared again at every further tick; its turn still starts once
    // and it stays Submitted while the first runs.
    for _ in 0..25 {
        orch.tick().await.unwrap();
    }
    assert_eq!(
        b_task(&bb, &second).state,
        batonly_core::a2a::TaskState::Submitted
    );
    assert_eq!(bb.router.turn_starts_of(&second), 1, "prepared many times");
    assert_eq!(bb.router.open_turns(&id), 2);
    orch.cancel_by_provider(&first).await.unwrap();
    until_b("the second task ran", || {
        b_task(&bb, &second).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    until_b("no open turn is left", || bb.router.open_turns(&id) == 0).await;
    assert_eq!(
        bb.router.profile_calls().last(),
        Some(&format!("disable {id}")),
        "the profile is off"
    );
    bb.daemon.shutdown().await;
}

/// GAP-5: a task cancelled while it waits for its copy's runtime is given
/// back to the router.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiter_cancelled_while_waiting_is_given_back() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("gone-b"), scratch("gone-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    bb.router.set_gate(Some(TurnGate::Wait {
        waiting_on: "runtime_busy",
        until: None,
    }));
    let orch = h.orchestrator();
    let t = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "wait for it"))
            .await,
    );
    until_b("the wait noted", || {
        b_task(&bb, &t).meta.get("waiting_on") == Some(&json!("runtime_busy"))
    })
    .await;
    assert!(bb.router.waiters_gone().is_empty());
    orch.cancel_by_provider(&t).await.unwrap();
    until_b("the waiter given back", || {
        bb.router.waiters_gone() == [t.clone()]
    })
    .await;
    bb.daemon.shutdown().await;
}

/// GAP-4: a turn the router can't start fails the task (resubmittable)
/// and leaves nothing open; the next task runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_that_cannot_start_fails_the_task_and_the_next_runs() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("nostart-b"), scratch("nostart-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let orch = h.orchestrator();
    bb.router.fail_turn_starts(1);
    let t = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c1", "no gateway"))
            .await,
    );
    until_b("the task failed", || {
        b_task(&bb, &t).state == batonly_core::a2a::TaskState::Failed
    })
    .await;
    let rec = b_task(&bb, &t);
    assert_eq!(rec.meta["reason"], "runtime_unavailable");
    assert_eq!(rec.meta["resubmittable"], true);
    assert!(
        bb.fake.submissions().is_empty(),
        "nothing reached the runtime"
    );
    assert_eq!(bb.router.open_turns(&id), 0);
    let t2 = task_id_of(
        &orch
            .handle_request(&a_id, None, send_message(&g, "c2", "again"))
            .await,
    );
    until_b("the next task ran", || {
        b_task(&bb, &t2).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    bb.daemon.shutdown().await;
}

/// GAP-6: the daemon ticks the router, and stops it with the connector.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_ticks_the_router_and_shuts_it_down() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("tick-b"), scratch("tick-a"));
    pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    until_b("the router ticked", || bb.router.ticks() >= 1).await;
    assert!(!bb.router.shut_down());
    let router = Arc::clone(&bb.router);
    bb.daemon.shutdown().await;
    assert!(router.shut_down(), "stopped with the connector");
}

/// Item 963 (#1797, Tess): while the copies' start fails because OpenClaw
/// is not ready, the command loop runs nothing (no `instance list`), so the
/// start records why for `connector doctor` (`daemon/copies_start`); once
/// the start succeeds the record is gone and the doctor no longer reads
/// "the copies wait for OpenClaw" from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_waiting_for_openclaw_is_recorded_for_the_doctor_until_it_succeeds() {
    use batonly_connector::daemon::copies_wait_for_openclaw;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("wait-oc-b"), scratch("wait-oc-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let fake = fake();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
    router.keep_failing_start(Some("OpenClaw has not named its version"));
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": false,
    })));
    let mut o = options(&b_dir, &fake);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(o).unwrap();
    // The start fails at once and records it; the daemon is not ready.
    until_b("the start's record", || copies_wait_for_openclaw(&b_dir)).await;
    assert!(
        !daemon.wait_ready(Duration::from_millis(300)).await,
        "still starting"
    );
    // OpenClaw answers but the copies still fail (another cause): the
    // record no longer says they wait for OpenClaw after the next try.
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": true,
    })));
    until_b("a try with OpenClaw ready", || {
        !copies_wait_for_openclaw(&b_dir)
    })
    .await;
    // OpenClaw not ready again, then the start succeeds: the record goes.
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": false,
    })));
    until_b("the record again", || copies_wait_for_openclaw(&b_dir)).await;
    router.keep_failing_start(None);
    assert!(daemon.wait_ready(T).await, "the start succeeded");
    assert!(!copies_wait_for_openclaw(&b_dir), "no record once started");
    daemon.shutdown().await;
}

/// Tess, 16 Dec: with the OpenClaw gateway down the connector exited after
/// 180 s (status 2) and was started again every 3 to 4 minutes. `serve`
/// now waits for as long as it takes: held down far longer than its
/// (short, injected) saying interval, it is still serving the daemon, the
/// doctor's record says the copies wait for OpenClaw from the first try,
/// and once OpenClaw answers it runs; a stop still ends it cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_keeps_waiting_while_the_runtime_is_down_and_runs_once_it_answers() {
    use batonly_connector::daemon::{Ended, copies_wait_for_openclaw, serve};
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("down-b"), scratch("down-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let fake = fake();
    fake.set_unavailable(true);
    let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
    router.keep_failing_start(Some("OpenClaw has not named its version"));
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": false,
    })));
    let mut o = options(&b_dir, &fake);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    ));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let adapter: Arc<dyn batonly_connector::runtime::RuntimeAdapter> = Arc::new(fake.clone());
    let serving = tokio::spawn(async move {
        serve(adapter, o, Duration::from_millis(200), async move {
            let _ = stopped.await;
        })
        .await
    });
    // The doctor's record from the first try on.
    until_b("the waiting record", || copies_wait_for_openclaw(&b_dir)).await;
    // Held down for many times the injected interval (the old wait gave up
    // after one): still serving.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!serving.is_finished(), "serve gave up: {:?}", serving.await);
    assert!(copies_wait_for_openclaw(&b_dir));
    // OpenClaw answers: the start succeeds, the runtime is ready, it runs.
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": true, "dead_end_verified": true,
        "openclaw_ready": true,
    })));
    router.keep_failing_start(None);
    fake.set_unavailable(false);
    until_b("the start done", || !copies_wait_for_openclaw(&b_dir)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!serving.is_finished(), "still running");
    stop.send(()).unwrap();
    let ended = tokio::time::timeout(T, serving).await.unwrap().unwrap();
    assert!(matches!(ended, Ok(Ended::Stopped)), "{ended:?}");
}

/// C87 (#1772, Tess, Linux): with per-requester copies and the OpenClaw
/// gateway down at connector start, the daemon writes `daemon/gateway_down`
/// with `copies: true`, so the app and the terminal show the with-copies
/// waiting line from the check's threshold; it goes away by itself once the
/// gateway answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::items_after_statements)]
async fn the_with_copies_waiting_line_shows_while_the_gateway_is_down_at_start() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use batonly_connector::daemon::gateway_not_answering;
    use batonly_connector::runtime::{
        AdapterError, CancelOutcome, GATEWAY_NOT_REACHABLE, Readiness, RuntimeAdapter,
        RuntimeHandle, RuntimeInfo, RuntimeSubmission, RuntimeUpdate,
    };
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("gw-down-copies-b"), scratch("gw-down-copies-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let inner = fake();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(inner.clone())));
    router.keep_failing_start(Some("OpenClaw has not named its version"));
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": false,
    })));
    let down = Arc::new(AtomicBool::new(true));
    struct DownGateway {
        inner: FakeAdapter,
        down: Arc<AtomicBool>,
    }
    #[async_trait::async_trait]
    impl RuntimeAdapter for DownGateway {
        fn info(&self) -> RuntimeInfo {
            self.inner.info()
        }
        fn capabilities(&self) -> AdapterCapabilities {
            self.inner.capabilities()
        }
        async fn readiness(&self) -> Readiness {
            if self.down.load(Ordering::SeqCst) {
                Readiness::Unavailable(GATEWAY_NOT_REACHABLE.to_owned())
            } else {
                self.inner.readiness().await
            }
        }
        async fn submit(&self, s: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
            self.inner.submit(s).await
        }
        async fn status(&self, h: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
            self.inner.status(h).await
        }
        async fn cancel(&self, h: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
            self.inner.cancel(h).await
        }
        async fn stop(&self) {
            self.inner.stop().await;
        }
    }
    let adapter: Arc<dyn RuntimeAdapter> = Arc::new(DownGateway {
        inner: inner.clone(),
        down: Arc::clone(&down),
    });
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::clone(&adapter));
    o.clock = Arc::new(common::MonotonicClock);
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(o).unwrap();
    // The with-copies waiting line shows once the gateway has not answered
    // for the check's threshold (25 s), with `copies: true`.
    until_b("the gateway-down record (with copies)", || {
        gateway_not_answering(&b_dir) == Some(true)
    })
    .await;
    // The gateway answers: the line goes back to normal by itself.
    down.store(false, Ordering::SeqCst);
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": true, "dead_end_verified": true,
        "openclaw_ready": true,
    })));
    router.keep_failing_start(None);
    until_b("the record gone", || {
        gateway_not_answering(&b_dir).is_none()
    })
    .await;
    daemon.shutdown().await;
}

/// C87 (#1772): the gateway named its version at start (so the copies'
/// router says `openclaw_ready: true`) and then stopped answering before the
/// copies' sync succeeded: the gateway-down record is still written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::items_after_statements)]
async fn the_waiting_line_also_shows_when_the_gateway_goes_down_after_naming_its_version() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use batonly_connector::daemon::wire::WireStore;
    use batonly_connector::runtime::{
        AdapterError, CancelOutcome, GATEWAY_NOT_REACHABLE, Readiness, RuntimeAdapter,
        RuntimeHandle, RuntimeInfo, RuntimeSubmission, RuntimeUpdate,
    };
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("gw-down-after-b"), scratch("gw-down-after-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let inner = fake();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(inner.clone())));
    // The version was named at start, but the sync fails now: the gateway is
    // no longer answering.
    router.keep_failing_start(Some("OpenClaw has not named its version"));
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": true,
    })));
    let down = Arc::new(AtomicBool::new(true));
    struct DownGateway {
        inner: FakeAdapter,
        down: Arc<AtomicBool>,
    }
    #[async_trait::async_trait]
    impl RuntimeAdapter for DownGateway {
        fn info(&self) -> RuntimeInfo {
            self.inner.info()
        }
        fn capabilities(&self) -> AdapterCapabilities {
            self.inner.capabilities()
        }
        async fn readiness(&self) -> Readiness {
            if self.down.load(Ordering::SeqCst) {
                Readiness::Unavailable(GATEWAY_NOT_REACHABLE.to_owned())
            } else {
                self.inner.readiness().await
            }
        }
        async fn submit(&self, s: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
            self.inner.submit(s).await
        }
        async fn status(&self, h: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
            self.inner.status(h).await
        }
        async fn cancel(&self, h: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
            self.inner.cancel(h).await
        }
        async fn stop(&self) {
            self.inner.stop().await;
        }
    }
    let adapter: Arc<dyn RuntimeAdapter> = Arc::new(DownGateway {
        inner: inner.clone(),
        down: Arc::clone(&down),
    });
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::clone(&adapter));
    o.clock = Arc::new(common::MonotonicClock);
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(o).unwrap();
    let wire = WireStore::open(&cdir.join("wire.sqlite")).unwrap();
    until_b("the gateway-down record", || {
        wire.meta("daemon/gateway_down").ok().flatten().is_some()
    })
    .await;
    daemon.shutdown().await;
}

/// C87 (#1772): with the gateway up but the copies' sync failing (a config
/// mismatch), no `daemon/gateway_down` record is written: the owner sees the
/// sync's own reason, not "OpenClaw isn't answering".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failing_sync_with_the_gateway_up_shows_no_gateway_down_line() {
    use batonly_connector::daemon::wire::WireStore;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("gw-up-copies-b"), scratch("gw-up-copies-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let fake = fake();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
    // The gateway has named its version (`openclaw_ready: true`) but the
    // copies' sync fails for a cause of its own (a config mismatch).
    router.keep_failing_start(Some("OpenClaw config does not match the template"));
    router.set_runtime_status(Some(json!({
        "runtime": "openclaw", "serving": false, "dead_end_verified": false,
        "openclaw_ready": true,
    })));
    let mut o = options(&b_dir, &fake);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    ));
    let daemon = Daemon::start(o).unwrap();
    let wire = WireStore::open(&cdir.join("wire.sqlite")).unwrap();
    // The start fails for a cause of its own (the gateway is up throughout):
    // the doctor's record is written, but no gateway-down record is.
    until_b("a failed start with the gateway up", || {
        wire.meta("daemon/copies_start").ok().flatten().is_some()
    })
    .await;
    assert_eq!(
        wire.meta("daemon/gateway_down").ok().flatten(),
        None,
        "the gateway is up: no gateway-down record"
    );
    daemon.shutdown().await;
}

/// GAP-9, GAP-10: a copy the runtime can't take in again at the start
/// fails alone: its tasks fail `runtime_unavailable`, the other copy serves.
/// Every unpurged copy was handed to the router, the peer expected only
/// for the ready ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_report_fails_only_the_copy_it_names() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a1_dir, a2_dir) = (scratch("rep-b"), scratch("rep-a1"), scratch("rep-a2"));
    let (_, a1_id) = pair(&relay, &b_dir, &a1_dir).await;
    let (_, a2_id) = pair(&relay, &b_dir, &a2_dir).await;
    let (f, rt) = (fake(), FakeInstanceRuntime::new());
    let bb = start_b_with(&b_dir, f.clone(), rt.clone()).await;
    let h = bb.h();
    let g1 = h.issue_tied(&a1_id, &auto_spec()).await.unwrap();
    let g2 = h.issue_tied(&a2_id, &auto_spec()).await.unwrap();
    let id = |c: Value| -> InstanceId { c["instance_id"].as_str().unwrap().parse().unwrap() };
    let (c1, c2) = (
        id(bb.copy_of(&a1_id).await.unwrap()),
        id(bb.copy_of(&a2_id).await.unwrap()),
    );
    drop(h);
    bb.daemon.shutdown().await;
    // The runtime can't take copy 1 in again.
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    router.fail_start_of(vec![c1.clone()]);
    let bb = start_b_router(&b_dir, f.clone(), rt, Arc::clone(&router), 0).await;
    let mut got = router.started_with();
    got.sort_by_key(|(i, _)| i.to_string());
    let mut want = vec![(c1.clone(), true), (c2.clone(), true)];
    want.sort_by_key(|(i, _)| i.to_string());
    assert_eq!(got, want, "both copies were handed over");
    assert_eq!(bb.copy_of(&a1_id).await.unwrap()["state"], "failed");
    assert_eq!(bb.copy_of(&a2_id).await.unwrap()["state"], "ready");
    let h2 = bb.h();
    let orch = h2.orchestrator();
    let t1 = task_id_of(
        &orch
            .handle_request(&a1_id, None, send_message(&g1, "c1", "to the failed copy"))
            .await,
    );
    let t2 = task_id_of(
        &orch
            .handle_request(&a2_id, None, send_message(&g2, "c1", "to the other"))
            .await,
    );
    until_b("the failed copy's task failed", || {
        b_task(&bb, &t1).state == batonly_core::a2a::TaskState::Failed
    })
    .await;
    assert_eq!(b_task(&bb, &t1).meta["reason"], "runtime_unavailable");
    until_b("the other copy served", || {
        b_task(&bb, &t2).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    bb.daemon.shutdown().await;
}

/// P6A2-06 (b): one payer per connector until 6b: a revision that would
/// change a ready copy's payer is refused (`mode_not_served`), and the copy
/// keeps its payer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_that_changes_a_ready_copys_payer_is_refused() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("payer-b"), scratch("payer-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let rt = FakeInstanceRuntime::new();
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut o = options(&b_dir, &f);
    o.mode2 = true;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    d.handle().issue_tied(&a_id, &auto_spec()).await.unwrap();
    let payer = |d: &Daemon| {
        let handle = d.handle();
        async move {
            let v = handle
                .instance_command(&json!({"op": "instance.list"}))
                .await;
            v["instances"][0]["payer"].as_str().unwrap().to_owned()
        }
    };
    assert_eq!(payer(&d).await, "provider");
    let spec = GrantSpec {
        modes: vec![2],
        ..auto_spec()
    };
    let e = d.handle().issue_tied(&a_id, &spec).await.unwrap_err();
    assert_eq!(e.code(), Some("mode_not_served"), "{e}");
    assert_eq!(payer(&d).await, "provider", "the copy keeps its payer");
    d.shutdown().await;
}

/// B1A-02: the daemon gives the real model proxy its resolver: a copy's
/// task starts its session on its copy's profile, and the shared profile
/// gets nothing. (Without the wiring a copy's task runs on the shared
/// profile.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_copys_task_runs_its_session_on_the_copys_profile_through_the_real_proxy() {
    use batonly_connector::mode2::{Mode1Metering, Mode2Settings, bind_mode1, mode1_prices};
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("wire-b"), scratch("wire-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let hm = batonly_connector::daemon::config::HermesModel {
        provider: "custom".into(),
        model: "test/model".into(),
        base_url: Some("http://127.0.0.1:9/v1".into()),
        api_key_env: None,
        api_key_file: None,
        friends: false,
    };
    let (proxy, endpoint) = bind_mode1(
        &hm.model,
        "http://127.0.0.1:9/v1".into(),
        None,
        Some(Mode1Metering {
            prices: mode1_prices(&hm),
            connector_dir: b_dir.clone(),
            friends: false,
        }),
    )
    .await
    .unwrap();
    let f = fake();
    f.set_default(Behaviour::Block);
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut o = options(&b_dir, &f);
    o.mode1_proxy = Some((
        proxy.into(),
        Mode2Settings {
            handover_quiet: Duration::ZERO,
            ..Mode2Settings::default()
        },
        batonly_connector::policy::Mode1Caps::default(),
    ));
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    assert!(d.wait_connected(T).await);
    let h = d.handle();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let rows = h.instance_command(&json!({"op": "instance.list"})).await;
    let id: InstanceId = rows["instances"][0]["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // The copy's profile on the proxy, as a router's `add` would make it.
    let wrapper = h.copy_proxy().expect("the proxy wrapper");
    let profile = batonly_proxy::ProfileId::new(id.as_str()).unwrap();
    wrapper
        .proxy()
        .add_profile(
            profile.clone(),
            batonly_proxy::profile::ProfileSpec {
                token: batonly_proxy::Secret::new("btyp_copy-token-0123456789abcdef"),
                payer: batonly_proxy::Payer::Provider,
                refuse_tools: false,
                allowed_tools: Vec::new(),
                probe_secret: None,
                idle_refusal: batonly_proxy::profile::IdleRefusal::default(),
            },
        )
        .unwrap();
    let task = task_id_of(
        &h.orchestrator()
            .handle_request(&a_id, None, send_message(&g, "c1", "work"))
            .await,
    );
    until_b("the turn runs", || f.submissions().len() == 1).await;
    assert_eq!(
        b_task_h(&h, &task).state,
        batonly_core::a2a::TaskState::Working
    );
    assert!(wrapper.session_running(&task));
    assert_eq!(
        wrapper.proxy().profile_idle_for(&profile),
        None,
        "the copy's profile runs the session"
    );
    assert!(
        wrapper.proxy().idle_for().is_some(),
        "the shared profile runs nothing"
    );
    // The shared profile's token is refused: no session of its own.
    let client: hyper_util::client::legacy::Client<_, http_body_util::Full<bytes::Bytes>> =
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build_http();
    let req = hyper::Request::post(format!("{}/chat/completions", wrapper.base_url()))
        .header(
            "authorization",
            format!("Bearer {}", endpoint.profile_token.expose()),
        )
        .header("content-type", "application/json")
        .body(http_body_util::Full::new(bytes::Bytes::from(
            json!({"model": "test/model", "messages": [{"role": "user", "content": "x"}]})
                .to_string(),
        )))
        .unwrap();
    let status = client.request(req).await.unwrap().status().as_u16();
    assert_ne!(status, 200, "the shared token gets nothing");
    drop(h);
    d.shutdown().await;
}

// ---- 12c PR 6a2 B1b: G2 at the commit and the lifecycle exits ----

/// B's connector for the copy tests with `[instances]` settings `f` adjusts.
async fn start_b_settings(
    b_dir: &Path,
    fake: FakeAdapter,
    rt: FakeInstanceRuntime,
    f: impl FnOnce(&mut CopiesSetup),
) -> B {
    let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
    let mut o = options(b_dir, &fake);
    let cdir = connector_dir(b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let mut setup = CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        router.clone(),
        fake_namespace(&cdir).unwrap(),
    );
    f(&mut setup);
    o.copies = Some(setup);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    B {
        daemon,
        fake,
        rt,
        router,
    }
}

/// G2 on a real daemon: a copy that fails while its task runs delivers no
/// result to A (the runtime finishes meanwhile), and the task ends
/// `runtime_unavailable`, resubmittable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_fails_mid_run_delivers_no_result() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("g2-b"), scratch("g2-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    f.set_default(Behaviour::Block);
    let bb = start_b_with(&b_dir, f.clone(), FakeInstanceRuntime::new()).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let copy: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let task = task_id_of(
        &h.orchestrator()
            .handle_request(&a_id, None, send_message(&g, "c1", "work"))
            .await,
    );
    until_b("the turn runs", || f.submissions().len() == 1).await;
    // The copy fails while the turn runs; the runtime answers right after.
    h.fail_copy_now(&copy).await.unwrap();
    f.rescript_running(&Behaviour::complete_text("THE OTHER PERSON'S RESULT"));
    until_b("the task ends", || b_task(&bb, &task).state.is_terminal()).await;
    let t = b_task(&bb, &task);
    assert_eq!(
        t.state,
        batonly_core::a2a::TaskState::Failed,
        "{:?}",
        t.meta
    );
    assert_eq!(t.meta["reason"], "runtime_unavailable");
    assert_eq!(t.meta["resubmittable"], true);
    assert!(t.artifacts.is_empty(), "no result was delivered");
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["state"], "failed");
    drop(h);
    bb.daemon.shutdown().await;
}

/// The failure is paired with the stop of the copy's proxy session, and the
/// profile is the router's alone to enable (B1A-05): a session start does not
/// turn the copy's token on, so a router that never enabled it leaves it
/// refused; the router's enable serves it; a mid-run failure stops the
/// copy's model session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_mid_run_failure_stops_the_copys_proxy_session_and_the_router_owns_the_profile() {
    use batonly_connector::mode2::{Mode1Metering, Mode2Settings, bind_mode1, mode1_prices};
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("pair-b"), scratch("pair-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let hm = batonly_connector::daemon::config::HermesModel {
        provider: "custom".into(),
        model: "test/model".into(),
        base_url: Some("http://127.0.0.1:9/v1".into()),
        api_key_env: None,
        api_key_file: None,
        friends: false,
    };
    let (proxy, _endpoint) = bind_mode1(
        &hm.model,
        "http://127.0.0.1:9/v1".into(),
        None,
        Some(Mode1Metering {
            prices: mode1_prices(&hm),
            connector_dir: b_dir.clone(),
            friends: false,
        }),
    )
    .await
    .unwrap();
    let f = fake();
    f.set_default(Behaviour::Block);
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut o = options(&b_dir, &f);
    o.mode1_proxy = Some((
        proxy.into(),
        Mode2Settings {
            handover_quiet: Duration::ZERO,
            ..Mode2Settings::default()
        },
        batonly_connector::policy::Mode1Caps::default(),
    ));
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    assert!(d.wait_connected(T).await);
    let h = d.handle();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let rows = h.instance_command(&json!({"op": "instance.list"})).await;
    let id: InstanceId = rows["instances"][0]["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let wrapper = h.copy_proxy().expect("the proxy wrapper");
    let profile = batonly_proxy::ProfileId::new(id.as_str()).unwrap();
    let token = "btyp_copy-token-0123456789abcdef";
    wrapper
        .proxy()
        .add_profile(
            profile.clone(),
            batonly_proxy::profile::ProfileSpec {
                token: batonly_proxy::Secret::new(token),
                payer: batonly_proxy::Payer::Provider,
                refuse_tools: false,
                allowed_tools: Vec::new(),
                probe_secret: None,
                idle_refusal: batonly_proxy::profile::IdleRefusal::default(),
            },
        )
        .unwrap();
    let task = task_id_of(
        &h.orchestrator()
            .handle_request(&a_id, None, send_message(&g, "c1", "work"))
            .await,
    );
    until_b("the session runs", || wrapper.session_running(&task)).await;
    // The session start did not enable the copy's profile: its token is
    // refused although a session runs on it.
    let client: hyper_util::client::legacy::Client<_, http_body_util::Full<bytes::Bytes>> =
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build_http();
    let call = || async {
        let req = hyper::Request::post(format!("{}/chat/completions", wrapper.base_url()))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(http_body_util::Full::new(bytes::Bytes::from(
                json!({"model": "test/model", "messages": [{"role": "user", "content": "x"}]})
                    .to_string(),
            )))
            .unwrap();
        client.request(req).await.unwrap().status().as_u16()
    };
    let disabled = call().await;
    assert!(
        [400, 401, 403].contains(&disabled),
        "a session start does not enable a copy's profile: {disabled}"
    );
    // The router's enable (what its `turn_started` does) serves it: the call
    // goes on to the (unreachable) upstream instead.
    wrapper.proxy().set_profile_enabled(&profile, true).unwrap();
    let enabled = call().await;
    assert_ne!(enabled, disabled, "enabled: {enabled}");
    // The copy fails mid-run: the task ends and its session stops.
    h.fail_copy_now(&id).await.unwrap();
    until_b("the session is stopped and the task ends", || {
        !wrapper.session_running(&task) && b_task_h(&h, &task).state.is_terminal()
    })
    .await;
    let t = h.orchestrator().store().task(&task).unwrap().unwrap();
    assert_eq!(
        t.state,
        batonly_core::a2a::TaskState::Failed,
        "{:?}",
        t.meta
    );
    assert_eq!(t.meta["reason"], "runtime_unavailable");
    drop(h);
    d.shutdown().await;
}

/// GAP-7, GAP-15 on a real daemon: the first tick measures the copies
/// (the 10-minute sweep runs at start), a copy over `max_instance_mb` with no
/// task open fails `instance_full`, `instance retry` refuses it while it is
/// full and makes it `ready` again once it is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweep_measures_copies_and_instance_retry_brings_a_full_copy_back() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("full-b"), scratch("full-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (f, rt) = (fake(), FakeInstanceRuntime::new());
    let small = |s: &mut CopiesSetup| s.settings.max_instance_mb = 1;
    let bb = start_b_settings(&b_dir, f.clone(), rt.clone(), small).await;
    bb.h().issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let blob = connector_dir(&b_dir)
        .join("batonly-shared")
        .join("instances")
        .join("fake")
        .join(&id)
        .join("blob");
    std::fs::write(&blob, vec![7u8; 2 * 1024 * 1024]).unwrap();
    bb.daemon.shutdown().await;
    // The restart's first tick runs the sweep and the measure.
    let bb = start_b_settings(&b_dir, f.clone(), rt, small).await;
    until_b_async("the copy is measured and failed", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "failed")
    })
    .await;
    let row = bb.copy_of(&a_id).await.unwrap();
    assert_eq!(row["failed"]["code"], "instance_full", "{row}");
    // Still full: refused.
    let v = bb
        .h()
        .instance_command(&json!({"op": "instance.retry", "instance": id}))
        .await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["reason"], "instance_full", "{v}");
    assert_eq!(v["code"], "instance_full", "{v}");
    // B makes room; the retry makes the copy ready again.
    std::fs::remove_file(&blob).unwrap();
    let v = bb
        .h()
        .instance_command(&json!({"op": "instance.retry", "instance": id}))
        .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["state"], "ready", "{v}");
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["state"], "ready");
    bb.daemon.shutdown().await;
}

/// D30 on a real daemon: a copy over `max_instance_mb` keeps running its
/// task (its result is delivered), and fails `instance_full` once the task
/// has ended, at the copy's idle point (the daemon's tick settles it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_full_is_applied_after_the_running_task_not_under_it() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("idle-b"), scratch("idle-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (f, rt) = (fake(), FakeInstanceRuntime::new());
    f.set_default(Behaviour::Block);
    let bb = start_b_settings(&b_dir, f.clone(), rt, |s| s.settings.max_instance_mb = 1).await;
    let h = bb.h();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = task_id_of(
        &h.orchestrator()
            .handle_request(&a_id, None, send_message(&g, "c1", "work"))
            .await,
    );
    until_b("the turn runs", || f.submissions().len() == 1).await;
    std::fs::write(
        connector_dir(&b_dir)
            .join("batonly-shared")
            .join("instances")
            .join("fake")
            .join(&id)
            .join("blob"),
        vec![7u8; 2 * 1024 * 1024],
    )
    .unwrap();
    // Measured while the task runs: over the limit, and still serving.
    h.measure_copies_now().await;
    assert_eq!(bb.copy_of(&a_id).await.unwrap()["state"], "ready");
    assert_eq!(
        b_task(&bb, &task).state,
        batonly_core::a2a::TaskState::Working
    );
    // The task finishes: its result is delivered, then the copy fails.
    f.rescript_running(&Behaviour::complete_text("finished"));
    until_b("the task completes", || {
        b_task(&bb, &task).state == batonly_core::a2a::TaskState::Completed
    })
    .await;
    until_b_async("the copy fails at its idle point", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "failed")
    })
    .await;
    assert_eq!(
        bb.copy_of(&a_id).await.unwrap()["failed"]["code"],
        "instance_full"
    );
    drop(h);
    bb.daemon.shutdown().await;
}

/// G2 on a real daemon, through the real commit gate (not a flag): the
/// copy's requester starts a key rotation **while the result is being
/// uploaded** (after the early check, before the commit), and the commit
/// inside the task's own transaction refuses it. The task ends
/// `runtime_unavailable` with no result, and the uploaded blob is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_rotation_during_the_blob_upload_is_refused_by_the_real_commit_gate() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("up-b"), scratch("up-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    f.set_default(Behaviour::Block);
    let blobs = Arc::new(batonly_connector::blob::MemoryBlobStore::new());
    let router = Arc::new(FakeCopyRouter::new(Arc::new(f.clone())));
    let mut o = options(&b_dir, &f);
    o.blobs = Some(blobs.clone());
    o.orchestrator.inline_result_limit = 40;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(FakeInstanceRuntime::new()),
        router,
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await && d.wait_connected(T).await);
    let h = d.handle();
    let g = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let id: InstanceId = h.instance_command(&json!({"op": "instance.list"})).await["instances"][0]
        ["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // The daemon's own store: the upload starts a rotation for the copy's
    // requester, as a key change arriving meanwhile would.
    let store = h.orchestrator().shared_store();
    let requester = store.instance(&id).unwrap().unwrap().requester_id;
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (store, armed) = (Arc::clone(&store), Arc::clone(&armed));
        blobs.on_put(move || {
            if armed.load(std::sync::atomic::Ordering::SeqCst) {
                store
                    .start_rotation(&requester, Timestamp::now().plus_seconds(3600))
                    .unwrap();
            }
        });
    }
    let task = task_id_of(
        &h.orchestrator()
            .handle_request(&a_id, None, send_message(&g, "c1", "work"))
            .await,
    );
    until_b("the turn runs", || f.submissions().len() == 1).await;
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    f.rescript_running(&Behaviour::complete_text(
        "a result far longer than the forty bytes the inline limit allows here",
    ));
    until_b("the task ends", || b_task_h(&h, &task).state.is_terminal()).await;
    let t = b_task_h(&h, &task);
    assert_eq!(
        t.state,
        batonly_core::a2a::TaskState::Failed,
        "{:?}",
        t.meta
    );
    assert_eq!(t.meta["reason"], "runtime_unavailable");
    assert!(t.artifacts.is_empty() && t.result_blobs.is_empty());
    assert_eq!(blobs.len(), 0, "the uploaded blob was deleted");
    drop(h);
    d.shutdown().await;
}

/// D-02 (R842-04): the measure of the copies runs as its own task, so a
/// measure that does not return does not stop the ticker (it ticks every
/// task, the sweeps and the settle of the copies).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_measure_does_not_stop_the_ticker() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("slowm-b"), scratch("slowm-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let rt = FakeInstanceRuntime::new();
    let bb = start_b_with(&b_dir, fake(), rt.clone()).await;
    bb.h().issue_tied(&a_id, &auto_spec()).await.unwrap();
    bb.daemon.shutdown().await;
    // The connector starts again with a copy: its first tick measures it,
    // and the runtime's measure waits.
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    rt.fault(
        FakeOp::Measure,
        1,
        Fault::Block {
            reached: reached.clone(),
            release: release.clone(),
        },
    );
    let bb = start_b_with(&b_dir, fake(), rt.clone()).await;
    tokio::time::timeout(T, reached.notified())
        .await
        .expect("the first tick's measure reached the runtime");
    let t0 = bb.h().passes();
    until_b("the ticker goes on while the measure waits", || {
        bb.h().passes() >= t0 + 3
    })
    .await;
    release.notify_one();
    bb.daemon.shutdown().await;
}

/// #279 step 6a and step 8 with a per-requester copy: B's own key change
/// holds the requester's copy (the grant it belonged to is revoked with the
/// old key, the copy is not purged), keeps the requester's runtime token,
/// and the start under the new key re-issues the grant and reattaches the
/// SAME copy to it (`reattach_held`, #786): the journal row goes `issued`,
/// the copy is `ready` under the new grant with a fresh token and the same
/// conversations, and the hold window is cleared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_key_change_holds_the_copy_keeps_the_token_and_the_reissue_reattaches_it() {
    use batonly_connector::daemon::own_rotation_grants::JournalStatus;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("bkc-b"), scratch("bkc-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let first: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(bb.rt.has_entry(&first));

    // The key change runs by itself to the promotion.
    h.rotation_begin().await.unwrap();
    until_b("the key change is promoted", || {
        h.rotation_status()
            .ok()
            .flatten()
            .is_some_and(|s| s.markers.promoted)
    })
    .await;
    // Held, not purged; the token was not dropped (no ordinary revocation).
    until_b_async("the copy held", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "held")
    })
    .await;
    assert!(bb.rt.has_entry(&first), "the copy's runtime entry stays");
    assert!(
        !bb.fake.dropped_peers().contains(&a_id),
        "the requester's runtime token stays"
    );
    let (fake, rt) = (bb.fake.clone(), bb.rt.clone());
    bb.daemon.shutdown().await;

    // The start under the new key. The re-issue reattaches the held copy:
    // B's own key change moves no requester device, so it is not a confirm.
    let again = start_b_with(&b_dir, fake, rt).await;
    let h = again.h();
    until_b("the re-issue is issued", || {
        h.rotation_status()
            .ok()
            .flatten()
            .and_then(|s| s.markers.journal.first().map(|r| r.status))
            .is_some_and(|s| s == JournalStatus::Issued)
    })
    .await;
    let row = h.rotation_status().unwrap().unwrap().markers.journal[0].clone();
    assert_eq!(row.status, JournalStatus::Issued);
    assert_eq!(row.error, None);
    let copy = again.copy_of(&a_id).await.unwrap();
    let still: InstanceId = copy["instance_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(still, first, "the same copy, not a new one");
    assert_eq!(copy["state"], "ready");
    assert_eq!(copy["grant_id"], row.new_grant, "moved to the new grant");
    let g = h.grant_for(&a_id).unwrap().unwrap();
    assert_eq!(g.grant_id.as_str(), row.new_grant, "the new grant");
    assert_eq!(g.status, GrantStatus::Active);
    assert!(again.rt.has_entry(&first));
    assert!(
        again.rt.token(&first).is_some(),
        "a fresh runtime token for the copy"
    );
    assert!(
        !again.fake.dropped_peers().contains(&a_id),
        "the token was never dropped"
    );
    again.daemon.shutdown().await;
}

/// R1 on the real path: the re-issue reattaches the held copy, and the grant
/// is then not stored (an unpairing recorded just before the store). The copy
/// is held again with its window and no new token, the row stays owed, and no
/// grant is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reissue_that_is_not_stored_leaves_the_copy_held_not_ready() {
    use batonly_connector::daemon::own_rotation_grants::JournalStatus;
    use batonly_connector::daemon::supervise::Faults;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("bkc-ns-b"), scratch("bkc-ns-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let first: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    h.rotation_begin().await.unwrap();
    until_b("the key change is promoted", || {
        h.rotation_status()
            .ok()
            .flatten()
            .is_some_and(|s| s.markers.promoted)
    })
    .await;
    until_b_async("the copy held", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "held")
    })
    .await;
    let (fake, rt) = (bb.fake.clone(), bb.rt.clone());
    bb.daemon.shutdown().await;

    let faults = Faults::new();
    faults.hold_point("issue_before_store");
    faults.hold_point("issue_copies_restored");
    let mut o = options(&b_dir, &fake);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        Arc::new(FakeCopyRouter::new(Arc::new(fake.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    o.test_commands = true;
    o.faults = Some(Arc::clone(&faults));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    until_b("the re-issue waits before the store", || {
        faults
            .command_log()
            .contains(&"start:issue_before_store".to_owned())
    })
    .await;
    let new_grant = h.rotation_status().unwrap().unwrap().markers.journal[0]
        .new_grant
        .clone();
    // Reattached, and about to be refused.
    assert!(rt.token(&first).is_some());
    let v = h.instance_command(&json!({"op": "instance.list"})).await;
    assert_eq!(v["instances"][0]["grant_id"], json!(new_grant), "{v:?}");
    assert_eq!(v["instances"][0]["state"], "ready", "{v:?}");
    let old_grant = h.rotation_status().unwrap().unwrap().markers.journal[0]
        .old_grant
        .clone();
    assert!(h.record_unpairing(&a_id).unwrap());
    faults.release_point("issue_before_store");
    // The refusal has put the copy back, and nothing else has run yet.
    until_b("the copies are put back", || {
        faults
            .command_log()
            .contains(&"start:issue_copies_restored".to_owned())
    })
    .await;
    let v = h.instance_command(&json!({"op": "instance.list"})).await;
    let copy = v["instances"][0].clone();
    assert_eq!(copy["state"], "held", "{copy:?}");
    assert_eq!(copy["grant_id"], json!(old_grant), "{copy:?}");
    assert!(rt.token(&first).is_none(), "the new token was removed");
    faults.release_point("issue_copies_restored");
    until_b("the re-issue was refused", || {
        let row = &h.rotation_status().unwrap().unwrap().markers.journal[0];
        row.error.is_some() || row.status == JournalStatus::Dropped
    })
    .await;
    assert!(
        h.orchestrator()
            .store()
            .grant(&new_grant.parse().unwrap())
            .unwrap()
            .is_none(),
        "no grant was stored"
    );
    // Never ready on a grant that does not exist: held again (or already
    // ended by the unpairing finishing), with no token.
    let v = h.instance_command(&json!({"op": "instance.list"})).await;
    for c in v["instances"].as_array().cloned().unwrap_or_default() {
        assert_ne!(c["state"], "ready", "{c:?}");
    }
    assert!(rt.token(&first).is_none(), "the new token was removed");
    d.shutdown().await;
}

/// R4: the re-issue reattaches the held copy and then the read of the grant
/// pointer fails: the copy is held again, not left ready on a grant that is
/// not stored. The retry then succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pointer_read_that_fails_after_the_reattach_holds_the_copy_again() {
    use batonly_connector::daemon::own_rotation_grants::JournalStatus;
    use batonly_connector::daemon::supervise::Faults;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("bkc-meta-b"), scratch("bkc-meta-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let bb = start_b(&b_dir).await;
    let h = bb.h();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let first: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    h.rotation_begin().await.unwrap();
    until_b("the key change is promoted", || {
        h.rotation_status()
            .ok()
            .flatten()
            .is_some_and(|s| s.markers.promoted)
    })
    .await;
    until_b_async("the copy held", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "held")
    })
    .await;
    let (fake, rt) = (bb.fake.clone(), bb.rt.clone());
    bb.daemon.shutdown().await;

    let faults = Faults::new();
    faults.hold_point("issue_copies_restored");
    faults.fail_issue_meta_once();
    let mut o = options(&b_dir, &fake);
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned()],
        Arc::new(rt.clone()),
        Arc::new(FakeCopyRouter::new(Arc::new(fake.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    o.test_commands = true;
    o.faults = Some(Arc::clone(&faults));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    until_b("the failed read put the copies back", || {
        faults
            .command_log()
            .contains(&"start:issue_copies_restored".to_owned())
    })
    .await;
    let v = h.instance_command(&json!({"op": "instance.list"})).await;
    let copy = v["instances"][0].clone();
    assert_eq!(copy["state"], "held", "{copy:?}");
    assert!(rt.token(&first).is_none(), "no token on a held copy");
    // Back on the old grant, with its hold window (a held copy shows the
    // window's end as its `keep_until`).
    let old_grant = h.rotation_status().unwrap().unwrap().markers.journal[0]
        .old_grant
        .clone();
    assert_eq!(copy["grant_id"], json!(old_grant), "{copy:?}");
    let rq: batonly_connector::instances::RequesterId =
        copy["requester_id"].as_str().unwrap().parse().unwrap();
    assert!(
        h.orchestrator()
            .store()
            .rotation_until(&rq)
            .unwrap()
            .is_some(),
        "the hold window is back"
    );
    faults.release_point("issue_copies_restored");
    // The retry reattaches and issues.
    until_b("the re-issue is issued", || {
        h.rotation_status()
            .ok()
            .flatten()
            .and_then(|s| s.markers.journal.first().map(|r| r.status))
            .is_some_and(|s| s == JournalStatus::Issued)
    })
    .await;
    assert_eq!(
        h.instance_command(&json!({"op": "instance.list"})).await["instances"][0]["state"],
        "ready"
    );
    d.shutdown().await;
}

/// 5a: a revision that adds a per-requester agent is held while its copy is
/// made; B revokes meanwhile. The issue is refused `superseded`, the copy it
/// made is purged (not kept as an ended copy), and no grant is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn an_issue_overtaken_while_its_copy_is_made_purges_that_copy() {
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("5a-copy-b"), scratch("5a-copy-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let mut o = options(&b_dir, &f);
    let mut ag = agents();
    ag.push(AgentSpec {
        id: "extra".into(),
        name: Some("extra".into()),
        description: None,
        skills: ag[0].skills.clone(),
        mode3: None,
    });
    o.agents = ag;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let rt = FakeInstanceRuntime::new();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned(), "extra".to_owned()],
        Arc::new(rt.clone()),
        Arc::new(FakeCopyRouter::new(Arc::new(f.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    let one = GrantSpec {
        agents: vec!["research".into()],
        ..auto_spec()
    };
    let g1 = h.issue_tied(&a_id, &one).await.unwrap();
    let both = GrantSpec {
        agents: vec!["research".into(), "extra".into()],
        base_grant_id: Some(g1.grant_id.clone()),
        base_revision: Some(g1.revision),
        ..auto_spec()
    };
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    rt.fault(
        FakeOp::Create,
        1,
        Fault::Block {
            reached: reached.clone(),
            release: release.clone(),
        },
    );
    let issue = {
        let (h, a_id) = (h.clone(), a_id.clone());
        tokio::spawn(async move { h.issue_grant(&a_id, &both).await })
    };
    tokio::time::timeout(T, reached.notified())
        .await
        .expect("the issue reached the creation of the new copy");
    let revoke = {
        let (h, a_id) = (h.clone(), a_id.clone());
        tokio::spawn(async move { h.revoke_grant(&a_id, "incident").await })
    };
    until_b("the revoke is committed", || {
        h.grant_for(&a_id)
            .unwrap()
            .is_some_and(|g| g.status == GrantStatus::Revoked)
    })
    .await;
    release.notify_one();
    let err = issue
        .await
        .unwrap()
        .expect_err("the overtaken issue is refused");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    // Straight after the refusal, before any sweep: the undo purged it
    // (kept with the expiry retention it would still be listed).
    let list = || async {
        let v = h.instance_command(&json!({"op": "instance.list"})).await;
        v["instances"].as_array().cloned().unwrap_or_default()
    };
    let now = list().await;
    assert!(
        !now.iter().any(|c| c["agent_id"] == "extra"),
        "the copy the refused issue made is gone: {now:?}"
    );
    revoke.await.unwrap().unwrap();
    assert_eq!(
        h.grant_for(&a_id).unwrap().unwrap().grant_id,
        g1.grant_id,
        "the stored grant is the revoked one"
    );
    d.shutdown().await;
}

/// 5a: a refusal that leaves the old grant live (a revision that is not
/// newer) leaves that grant's copy ready, and purges only the copy the
/// refused issue made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_refusal_that_leaves_the_grant_live_leaves_its_copy() {
    use batonly_connector::daemon::supervise::Faults;
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("5a-live-b"), scratch("5a-live-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let f = fake();
    let mut o = options(&b_dir, &f);
    let mut ag = agents();
    ag.push(AgentSpec {
        id: "extra".into(),
        name: Some("extra".into()),
        description: None,
        skills: ag[0].skills.clone(),
        mode3: None,
    });
    o.agents = ag;
    let faults = Faults::new();
    o.test_commands = true;
    o.faults = Some(Arc::clone(&faults));
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let rt = FakeInstanceRuntime::new();
    o.copies = Some(CopiesSetup::new(
        ["research".to_owned(), "extra".to_owned()],
        Arc::new(rt.clone()),
        Arc::new(FakeCopyRouter::new(Arc::new(f.clone()))),
        fake_namespace(&cdir).unwrap(),
    ));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await);
    let h = d.handle();
    let one = GrantSpec {
        agents: vec!["research".into()],
        ..auto_spec()
    };
    let g1 = h.issue_tied(&a_id, &one).await.unwrap();
    let both = GrantSpec {
        agents: vec!["research".into(), "extra".into()],
        base_grant_id: Some(g1.grant_id.clone()),
        base_revision: Some(g1.revision),
        ..auto_spec()
    };
    faults.hold_point("issue_before_store");
    let issue = {
        let (h, a_id) = (h.clone(), a_id.clone());
        tokio::spawn(async move { h.issue_grant(&a_id, &both).await })
    };
    until_b("the issue waits before the store", || {
        faults
            .command_log()
            .contains(&"start:issue_before_store".to_owned())
    })
    .await;
    let mut newer = g1.clone();
    newer.revision += 10;
    assert!(h.orchestrator().store().put_grant(&newer).unwrap());
    faults.release_point("issue_before_store");
    let err = issue.await.unwrap().expect_err("not newer: refused");
    assert_eq!(err.code(), Some("stale_revision"), "{err}");
    let v = h.instance_command(&json!({"op": "instance.list"})).await;
    let now = v["instances"].as_array().cloned().unwrap_or_default();
    assert!(
        !now.iter().any(|c| c["agent_id"] == "extra"),
        "the copy the refused issue made is gone: {now:?}"
    );
    let research: Vec<_> = now.iter().filter(|c| c["agent_id"] == "research").collect();
    assert_eq!(research.len(), 1, "{now:?}");
    assert_eq!(
        research[0]["state"], "ready",
        "the live grant's copy is not ended by the undo"
    );
    d.shutdown().await;
}

/// #409: a per-requester copy is released at expiry by construction. The
/// start sweep ends the expired grant's copy (`expired`, then retained), the runtime is never asked to clean a shared agent (nothing is
/// shared), and the next requester is granted the agent with a copy of
/// their own, as it would be while the first grant was still live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_grant_releases_its_copy_without_cleaning_a_shared_agent() {
    use batonly_connector::clock::{Clock as _, ManualClock};
    common::watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("cexp-b"), scratch("cexp-a"), scratch("cexp-c"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let clock = ManualClock::new(Timestamp::now());
    let fake = fake();
    fake.set_cleanable(true);
    let rt = FakeInstanceRuntime::new();
    let start = |fake: FakeAdapter, rt: FakeInstanceRuntime| {
        let (b_dir, clock) = (b_dir.clone(), clock.clone());
        async move {
            let router = Arc::new(FakeCopyRouter::new(Arc::new(fake.clone())));
            let mut o = options(&b_dir, &fake);
            o.clock = Arc::new(clock);
            let cdir = connector_dir(&b_dir);
            std::fs::create_dir_all(&cdir).unwrap();
            o.copies = Some(CopiesSetup::new(
                ["research".to_owned()],
                Arc::new(rt.clone()),
                router.clone(),
                fake_namespace(&cdir).unwrap(),
            ));
            let daemon = Daemon::start(o).unwrap();
            assert!(daemon.wait_ready(T).await, "daemon reconciled");
            assert!(daemon.wait_connected(T).await, "daemon connected");
            B {
                daemon,
                fake,
                rt,
                router,
            }
        }
    };
    let bb = start(fake.clone(), rt.clone()).await;
    let h = bb.h();
    let spec = GrantSpec {
        expires_at: Some(clock.now().plus_seconds(60)),
        ..auto_spec()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    let first: InstanceId = bb.copy_of(&a_id).await.unwrap()["instance_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(bb.rt.has_entry(&first));
    bb.daemon.shutdown().await;

    // The grant expires while B is stopped; the start sweep finds it.
    clock.advance(120);
    let bb = start(fake.clone(), rt.clone()).await;
    // Ended `expired` and kept for `after_expiry_days` (retention), not
    // serving anyone.
    until_b_async("the expired grant's copy ended", || async {
        bb.copy_of(&a_id)
            .await
            .is_some_and(|c| c["state"] == "retained")
    })
    .await;
    assert!(
        fake.clean_calls().is_empty(),
        "a copy-served agent is never cleaned as a shared one"
    );
    bb.h().issue_tied(&c_id, &auto_spec()).await.unwrap();
    assert!(bb.copy_of(&c_id).await.is_some());
    bb.daemon.shutdown().await;
}
