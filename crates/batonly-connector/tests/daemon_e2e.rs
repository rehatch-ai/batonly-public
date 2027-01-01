//! End to end on one machine, no network: an in-process relay, two device
//! identities in their own data directories, pairing, a grant from B, a
//! task from A through B's connector daemon to the fake runtime, and the
//! result back to A. Also: a revoked grant, a replayed envelope, a
//! connector restart mid-task (interrupted, and reattached), and a cancel
//! from A that reaches the adapter.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::assert_is_empty
)]
// Tests open the connector's SQLite files directly; product code goes
// through `sqlite_open` (the crate's `clippy.toml`, #1337).
#![allow(clippy::disallowed_methods)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use batonly_client::model::{Caps, TaskState, TaskView};
use batonly_client::requester::{Requester, RequesterError, SendTask};
use batonly_client::store::Store;
use batonly_connector::daemon::reverify::Stage;
use batonly_connector::daemon::{
    AgentSpec, CommandOutcome, Daemon, DaemonOptions, GrantSpec, ReceiveOutcome, RelayTiming,
    SkillSpec,
};
use batonly_connector::runtime::fake::{Behaviour, FakeAdapter, RestartBehaviour, openclaw_like};
use batonly_connector::runtime::{AdapterCapabilities, CancelSupport};
use batonly_core::envelope::ErrorCode;
use batonly_core::grant::GrantStatus;
use batonly_core::pairing::{Confirmation, PairingPayload};
use batonly_core::types::{DeviceId, Timestamp, Uuid7};
use batonly_relay::mailbox::MemoryMailbox;
use batonly_relay_client::client::{Client, ClientError, Options as ClientOptions};
use batonly_relay_client::device_dir::{DataDir, StoredPeer};
use batonly_relay_client::pairing::{self, Decision, Device, Inviter, Paired, PairingUi};
use common::IssueTied as _;
use serde_json::{Value, json};

mod common;
/// Item 1634's wait for the grant and the card (names its stage), in its own file.
mod daemon_e2e_1634;
/// Item 865's tests (the grant at admission follows the owner's switches), in their own file.
mod daemon_e2e_865;
/// C17's tests (one friend at a time, said plainly), in their own file.
mod daemon_e2e_c17;
/// C44's test (the six-word check leaves a friend already in working), in its own file.
mod daemon_e2e_c44;
/// C46's tests (the card's name and the person on the lists), in their own file.
mod daemon_e2e_c46;
/// C49's tests (the owner's notices), in their own file.
mod daemon_e2e_c49;

/// The CLI's way of queuing a command (`batonly` sends the person's yes,
/// `confirmed: true`, on every dialog op it queues: the typed command is
/// the confirmation). The tests that check the refusal without it use
/// [`batonly_connector::daemon::submit_command`] itself.
async fn submit_command(
    dir: &Path,
    body: &Value,
    wait: Duration,
) -> Result<CommandOutcome, batonly_connector::daemon::DaemonError> {
    batonly_connector::daemon::submit_command(
        dir,
        &batonly_connector::daemon::with_user_confirmation(body),
        wait,
    )
    .await
}
#[cfg(unix)]
mod openclaw_fake;

// C16 erase (#1417): the first OpenClaw friend at each exit.
#[cfg(unix)]
#[path = "daemon_e2e/erase_every_friend.rs"]
mod erase_every_friend;

// Boxed runtime and box task service: per-friend task data and sessions at
// each exit.
#[cfg(unix)]
#[path = "daemon_e2e/box_erase_every_friend.rs"]
mod box_erase_every_friend;

// C53 (#1454): the app joins on an invite link.
#[path = "daemon_e2e/app_joins_c53.rs"]
mod app_joins_c53;

use common::watchdog;

/// How long a wait may take. Windows runners are several times slower here
/// (a 15 ms timer tick, slower durable commits, and stalls shared by every
/// test in the binary), so they get more.
// A backstop for waits on events, not a timing check: a loaded CI runner
// can take far longer than a quiet machine, and only a real hang should
// reach it.
//
// A GitHub-hosted runner sets `BATONLY_E2E_WAIT_SECS` (ci.yml, item 1634;
// item 2086 for this wait): when it is a positive number of seconds it
// replaces the default. It is read when the test binary is built (`T` is a
// constant used in many files), so it must be set in the step that runs
// `cargo test`; rustc tracks it, so a changed value rebuilds the binary.
// Unset, empty, zero or anything that is not a plain number keeps the default.
const T: Duration = Duration::from_secs(wait_secs(
    option_env!("BATONLY_E2E_WAIT_SECS"),
    if cfg!(windows) { 180 } else { 120 },
));

/// `env` as a positive number of seconds (spaces around it are ignored), else `default`.
const fn wait_secs(env: Option<&str>, default: u64) -> u64 {
    let Some(s) = env else { return default };
    let b = s.as_bytes();
    let (mut i, mut end) = (0, b.len());
    while i < end && b[i] == b' ' {
        i += 1;
    }
    while end > i && b[end - 1] == b' ' {
        end -= 1;
    }
    if i == end || end - i > 9 {
        return default;
    }
    let mut n: u64 = 0;
    while i < end {
        if b[i] < b'0' || b[i] > b'9' {
            return default;
        }
        n = n * 10 + (b[i] - b'0') as u64;
        i += 1;
    }
    if n == 0 { default } else { n }
}

/// Whether A has B's wall-clock caps and start, from any event that carried
/// them. The wait must not require `WORKING`: a loaded runner can delay
/// requester sync past B's 3 s ceiling, so the first state A sees is already
/// `FAILED`, while B's caps and the start are kept.
fn saw_bs_wall_clock(t: &TaskView) -> bool {
    t.b_caps.is_some() && t.wall_clock_started_at.is_some()
}

#[test]
fn saw_bs_wall_clock_needs_caps_and_start_not_working() {
    let view = |state: Option<TaskState>, caps: bool, start: bool| -> TaskView {
        let mut t: TaskView = serde_json::from_value(json!({
            "local_id": "l1", "task_id": null, "context_id": "c1",
            "agent_key": "peer/agent", "agent_name": "agent", "peer_name": "B",
            "skill_id": null, "mode": 1, "caps": {}, "title": "t", "prompt": "p",
            "attachments": [], "delivery": "sending", "state": null,
            "reason": null, "waiting_on": null, "status_message": null,
            "resubmittable": null, "artifacts": [], "usage": null, "timeline": [],
            "results_dir": null, "created_at": "2026-11-18T00:00:00Z",
            "updated_at": "2026-11-18T00:00:00Z", "version": 0,
            "status": "sending", "status_label": ""
        }))
        .unwrap();
        t.state = state;
        if caps {
            t.b_caps = Some(Caps {
                wall_clock_s: Some(3),
                ..Caps::default()
            });
        }
        if start {
            t.wall_clock_started_at = Some("2026-11-18T00:00:00Z".into());
        }
        t
    };
    assert!(!saw_bs_wall_clock(&view(None, false, false)), "neither");
    assert!(
        !saw_bs_wall_clock(&view(Some(TaskState::Working), true, false)),
        "no start yet"
    );
    assert!(
        !saw_bs_wall_clock(&view(Some(TaskState::Working), false, true)),
        "no caps yet"
    );
    assert!(
        saw_bs_wall_clock(&view(Some(TaskState::Working), true, true)),
        "WORKING with caps and start"
    );
    assert!(
        saw_bs_wall_clock(&view(Some(TaskState::Failed), true, true)),
        "FAILED after WORKING keeps both"
    );
}

#[test]
fn wait_secs_takes_a_positive_number_only() {
    assert_eq!(wait_secs(None, 120), 120);
    assert_eq!(wait_secs(Some(""), 120), 120);
    assert_eq!(wait_secs(Some("0"), 120), 120);
    assert_eq!(wait_secs(Some("-5"), 120), 120);
    assert_eq!(wait_secs(Some("abc"), 120), 120);
    assert_eq!(wait_secs(Some("12x"), 120), 120);
    assert_eq!(wait_secs(Some("1234567890"), 120), 120);
    assert_eq!(wait_secs(Some("300"), 120), 300);
    assert_eq!(wait_secs(Some(" 300 "), 120), 300);
    assert_eq!(wait_secs(Some("+300"), 120), 120);
    assert_eq!(wait_secs(Some("\t300"), 120), 120);
    assert_eq!(wait_secs(Some("000300"), 120), 300);
    assert_eq!(wait_secs(Some("123456789"), 120), 123_456_789);
}

/// Poll `cond` every `every` until it holds; panic naming `what` after
/// [`T`]. Returns when it held.
async fn poll_until(
    what: &str,
    every: Duration,
    mut cond: impl FnMut() -> bool,
) -> tokio::time::Instant {
    let deadline = tokio::time::Instant::now() + T;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out after {T:?} waiting for {what}"
        );
        tokio::time::sleep(every).await;
    }
    tokio::time::Instant::now()
}

struct Relay {
    running: batonly_relay::Running,
}

impl Relay {
    async fn start() -> Self {
        Self::start_at("127.0.0.1:0".parse().unwrap()).await
    }

    async fn start_at(listen: std::net::SocketAddr) -> Self {
        Self::start_with(listen, Arc::new(MemoryMailbox::new()), |_| {}).await
    }

    /// A relay at `listen` on `mailbox` (kept across a restart), with
    /// `change` made to its config.
    async fn start_with(
        listen: std::net::SocketAddr,
        mailbox: Arc<MemoryMailbox>,
        change: impl FnOnce(&mut batonly_relay::config::Config),
    ) -> Self {
        let mut c = batonly_relay::config::Config {
            listen,
            relay_id: "127.0.0.1".to_owned(),
            ..batonly_relay::config::Config::default()
        };
        c.timeouts.sweep_ms = 3_600_000;
        c.timeouts.shutdown_grace_ms = 2_000;
        change(&mut c);
        let running = batonly_relay::start(
            c,
            mailbox,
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
    common::Scratch::new("batonly-e2e", name)
}

/// Matches at once and saves the pair to the data directory.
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

/// Pair B (inviter) and A (joiner) over the relay, as `batonly pair show`
/// and `pair join` do. Returns (B's, A's) device IDs.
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
        description: Some("Summarises things. Shared by Sam.".into()),
        skills: vec![SkillSpec {
            id: "summarise".into(),
            name: Some("Summarise".into()),
            description: Some("Summarise a text".into()),
            tags: vec![],
        }],
        mode3: None,
    }]
}

fn caps() -> AdapterCapabilities {
    AdapterCapabilities {
        cancel: CancelSupport::Stops,
        poll_interval: Duration::from_millis(5),
        ..openclaw_like()
    }
}

async fn start_b(b_dir: &Path, fake: &FakeAdapter) -> Daemon {
    start_b_acting(b_dir, fake, true).await
}

/// `act`: whether the daemon acts on committed payloads (false holds them
/// in the inbox, to stop between the ack and the action).
async fn start_b_acting(b_dir: &Path, fake: &FakeAdapter, act: bool) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.act_on_inbox = act;
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    assert!(d.wait_connected(T).await, "daemon connected");
    d
}

/// A's side, connected.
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

    /// Sync until `cond` holds, or panic after the timeout.
    async fn until(&mut self, what: &str, cond: impl FnMut(&Requester) -> bool) {
        assert!(
            self.until_within(T, what, cond).await,
            "timed out after {T:?} waiting for {what}"
        );
    }

    /// Sync until `cond` holds (true), or `within` has passed (false).
    async fn until_within(
        &mut self,
        within: Duration,
        what: &str,
        mut cond: impl FnMut(&Requester) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if cond(&self.req) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            let req = &mut self.req;
            // `sync` returns only after 200 ms with nothing new: traffic that
            // never pauses would keep it, and this deadline, going forever.
            let synced = req
                .sync(
                    &mut self.client,
                    Duration::from_millis(200),
                    |_: &Store| tokio::time::Instant::now() >= deadline,
                    |_| {},
                )
                .await;
            match synced {
                Ok(()) => {}
                // The relay closes a long-lived connection normally (code
                // 1000: idle, or the device purged) under load too (#540):
                // connect again and keep waiting until the deadline. Any
                // other close (4009 replaced, 4008 rate limited, ...) is a
                // failure.
                Err(RequesterError::Relay(ClientError::Closed(Some(1000)))) => {
                    self.reconnect(deadline, what).await;
                }
                Err(RequesterError::Relay(ClientError::Closed(code))) => {
                    panic!(
                        "sync while waiting for {what}: the relay closed the connection with code {code:?}"
                    )
                }
                Err(e) => panic!("sync while waiting for {what}: {e}"),
            }
        }
    }

    /// A new relay connection after a close, retried until `deadline`.
    async fn reconnect(&mut self, deadline: tokio::time::Instant, what: &str) {
        let url = self.req.any_relay().unwrap();
        loop {
            match self.req.connect(&url).await {
                Ok(c) => {
                    self.client = c;
                    return;
                }
                Err(e) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "timed out after {T:?} waiting for {what}: the relay closed the connection (1000) and connecting again failed: {e}"
                    );
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    fn task_state(&self, local_id: &str) -> Option<TaskState> {
        self.req
            .store()
            .task(local_id)
            .unwrap()
            .and_then(|t| t.state)
    }
}

async fn issue_grant_via_cli(b_dir: &Path, a: &DeviceId) {
    let out = submit_command(
        b_dir,
        &json!({"op": "grant.issue", "peer": a, "spec": common::tied(None, auto_spec())}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(v["ok"], true, "{v}");
}

fn send(a: &mut A, b: &DeviceId, text: &str) -> String {
    a.req
        .send_task(
            b,
            &SendTask {
                text: text.into(),
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_runs_end_to_end_and_a_replay_is_dropped() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("happy-b"), scratch("happy-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Five bullet points."));
    let daemon = start_b(&b_dir, &fake).await;

    // B grants A access through the CLI's command queue.
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    let grant = a.req.grant(&b).unwrap().unwrap();
    assert_eq!(grant.status, GrantStatus::Active);
    assert_eq!(grant.requester, a_id);
    // The card verifies against the grant with A's own checks.
    let card = &a.req.cards(&b).unwrap()[0];
    let offer =
        batonly_client::cards::summarize(card, &grant, &b, "Sam", Timestamp::now()).unwrap();
    assert_eq!(offer.agent_id, "research");
    assert_eq!(offer.modes, [1]);
    assert_eq!(offer.skills[0].id, "summarise");

    // A sends; capture the sealed request for the replay check below.
    let local = send(&mut a, &b, "Summarise the report in five bullet points.");
    let sealed: Value =
        serde_json::from_slice(&a.req.store().outbox_pending().unwrap()[0].bytes).unwrap();
    a.until("COMPLETED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Completed))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert!(view.task_id.is_some());
    assert_eq!(view.artifacts.len(), 1);
    assert_eq!(
        view.artifacts[0].text.as_deref(),
        Some("Five bullet points.")
    );
    // The runtime got the text, framed (#141), from the right peer, and
    // never Batonly metadata.
    let subs = fake.submissions();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].peer, a_id);
    assert_eq!(subs[0].agent_id, "research");
    // #427: the skill A chose comes first, as a connector-written line.
    assert_eq!(
        subs[0].message.parts[0].text.as_deref(),
        Some("[Batonly] The requester chose skill summarise.")
    );
    assert_eq!(
        subs[0].message.parts[1].text.as_deref(),
        Some("[Message from the requester]\nSummarise the report in five bullet points.")
    );

    // The same envelope again (a relay replaying it past its de-dup) is
    // dropped as a replay, and nothing runs twice.
    let h = daemon.handle();
    assert_eq!(
        h.receive_envelope(&sealed),
        ReceiveOutcome::Dropped(ErrorCode::Replay)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.submissions().len(), 1);

    // B's audit log for the grant verifies.
    let log =
        batonly_connector::audit::log_path(&b_dir.join("connector").join("audit"), &grant.grant_id);
    h.orchestrator().release_audit_log(&grant.grant_id);
    let records = batonly_connector::audit::verify(&log, &grant.grant_id, None).unwrap();
    assert!(records.len() >= 2, "grant issued and task admitted");

    // The seen set is durable: after a restart the same envelope is still
    // a replay.
    daemon.shutdown().await;
    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(
        daemon.handle().receive_envelope(&sealed),
        ReceiveOutcome::Dropped(ErrorCode::Replay)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.submissions().len(), 1);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_grant_is_refused() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("revoke-b"), scratch("revoke-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;

    // B revokes; A has not heard yet and sends under the grant it holds.
    h.revoke_grant(&a_id, "done for now").await.unwrap();
    let local = send(&mut a, &b, "One more thing");
    a.until("REJECTED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Rejected))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("grant_revoked"));
    assert!(fake.submissions().is_empty(), "nothing reached the runtime");
    // A now holds the revoked revision and refuses to send under it.
    a.until("grant.revoke", |r| {
        r.grant(&b).unwrap().unwrap().status == GrantStatus::Revoked
    })
    .await;
    assert!(
        a.req
            .send_task(
                &b,
                &SendTask {
                    text: "again".into(),
                    ..SendTask::default()
                }
            )
            .is_err()
    );
    // B grants again: a new grant, whose card starts at revision 1 again;
    // A keys cards by grant, so it takes it.
    let old = a.req.grant(&b).unwrap().unwrap().grant_id;
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    a.until("the new grant and its card", |r| {
        r.grant(&b)
            .unwrap()
            .is_some_and(|g| g.grant_id != old && g.status == GrantStatus::Active)
            && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    let card = &a.req.cards(&b).unwrap()[0];
    assert_eq!(batonly_client::cards::card_revision(card), Some(1));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_from_a_reaches_the_adapter() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cancel-b"), scratch("cancel-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "Take your time");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    a.req.cancel_task(&local).unwrap();
    a.until("CANCELED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Canceled))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("canceled_by_requester"));
    assert_eq!(
        fake.cancel_calls().len(),
        1,
        "the adapter was told to cancel"
    );
    daemon.shutdown().await;
}

/// Wait, by state, until B's store (read from disk, the daemon being dead)
/// shows the task still working. Fails at once, with the task's record
/// (state, status message, when it ended), if the task is already terminal or
/// the store holds none: the killed daemon's end of it came first. Fails with
/// the same record if the bound passes first.
async fn wait_task_open_in_b(b_dir: &Path) {
    use batonly_core::a2a::TaskState as S;
    let store =
        batonly_connector::store::TaskStore::open(&b_dir.join("connector").join("tasks.sqlite"))
            .unwrap();
    let deadline = tokio::time::Instant::now() + T;
    loop {
        let all = store.tasks_in_states(&S::ALL).unwrap();
        let working = all.len() == 1 && all[0].state == S::Working;
        let ended = all.is_empty() || all.iter().any(|t| t.state.is_terminal());
        if working {
            return;
        }
        assert!(
            !ended && tokio::time::Instant::now() < deadline,
            "after the kill, B's store should hold one WORKING task before the runtime restarts; it holds {:?}",
            all.iter()
                .map(|t| (
                    &t.task_id,
                    t.state,
                    t.status_message.as_ref(),
                    t.terminal_at
                ))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The connector dies mid-task. `keep` says whether the runtime kept the
/// task over the restart; `resubmit`, that A then resubmits the
/// interrupted task.
async fn restart_mid_task(name: &str, keep: bool, resubmit: bool) {
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch(&format!("{name}-b")), scratch(&format!("{name}-a")));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // Runs until released below, so the restart always lands mid-task (a
    // poll count would race the timer: 1500 polls of 5 ms take ~25 s on
    // Windows, whose timer ticks every 15 ms).
    fake.script(Behaviour::Block);
    fake.set_restart_behaviour(if keep {
        RestartBehaviour::Keep
    } else {
        RestartBehaviour::Vanish
    });
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    // The connector process dies; the runtime restarts too.
    daemon.kill().await;
    // `kill` waits only a bounded time for the old daemon's drivers. Before
    // the runtime restarts, check that B's store still shows the task
    // working: if a driver already ended it, this fails here with the
    // task's record instead of as an empty reconcile report below (#1913).
    // It diagnoses that state at this point; it does not stop a driver that
    // outlives `kill` afterwards.
    wait_task_open_in_b(&b_dir).await;
    fake.restart(0);
    let daemon = start_b(&b_dir, &fake).await;
    if keep {
        // Reconciled (start_b waits for it); the kept task finishes only
        // now, so its end can only come through the reattached driver.
        fake.release_blocked(&Behaviour::complete_text("done after the restart"));
    }

    let want = if keep {
        TaskState::Completed
    } else {
        TaskState::Failed
    };
    a.until("the task's end", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(want))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    if keep {
        assert_eq!(
            view.artifacts[0].text.as_deref(),
            Some("done after the restart")
        );
    } else {
        assert_eq!(view.reason.as_deref(), Some("interrupted"));
        assert_eq!(view.resubmittable, Some(true));
    }
    // What reconciliation decided, exactly.
    let report = daemon.handle().last_reconcile().unwrap();
    if keep {
        assert_eq!(report.reattached.len(), 1, "{report:?}");
        assert_eq!(report.interrupted.len(), 0, "{report:?}");
    } else {
        assert_eq!(report.interrupted.len(), 1, "{report:?}");
        assert_eq!(report.reattached.len(), 0, "{report:?}");
    }
    // The request was acked before the restart and never ran twice.
    assert_eq!(fake.submissions().len(), 1);
    assert!(a.task_state(&local).is_some_and(TaskState::is_terminal));
    if resubmit {
        // A asks again (task-lifecycle.md § Resubmission, by A).
        fake.script(Behaviour::complete_text("done on the second attempt"));
        let r = a
            .req
            .resubmit_task_minting(&local, Vec::new())
            .await
            .unwrap();
        assert_eq!(r.task.resubmit_of.as_deref(), Some(local.as_str()));
        assert_eq!(r.task.context_id, view.context_id);
        assert!(r.old.resubmitted);
        let again = r.task.local_id.clone();
        a.until("the second attempt", |r| completed(r, &again))
            .await;
        let done = a.req.store().task(&again).unwrap().unwrap();
        assert_eq!(
            done.artifacts[0].text.as_deref(),
            Some("done on the second attempt")
        );
        assert_ne!(done.task_id, view.task_id, "a new task on B");
        assert_eq!(fake.submissions().len(), 2);
        // Once only.
        let e = a.req.resubmit_task_minting(&local, Vec::new()).await;
        assert!(e.is_err(), "{e:?}");
        assert!(a.req.store().task(&local).unwrap().unwrap().resubmitted);
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connector_restart_mid_task_interrupts_it_once() {
    watchdog();
    Box::pin(restart_mid_task("restart-vanish", false, false)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resubmits_a_task_interrupted_by_a_restart() {
    watchdog();
    Box::pin(restart_mid_task("restart-resubmit", false, true)).await;
}

/// G4a: `connector.stop` over the control socket (the pipe on Windows)
/// ends the process as SIGTERM does: `wait_for_end` answers `Stopped`, the
/// answer reaches the caller first, and a task that was running ends
/// *Interrupted* when the connector starts again.
#[allow(clippy::many_single_char_names)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connector_stop_ends_the_process_and_interrupts_a_running_task() {
    use batonly_connector::control_client::{Stream, pointer_path};
    use batonly_connector::daemon::{Ended, wait_for_end};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("stop-op-b"), scratch("stop-op-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    fake.set_restart_behaviour(RestartBehaviour::Vanish);
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.control_socket = true;
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    // Ask over the socket.
    let pointer: Value =
        serde_json::from_slice(&std::fs::read(pointer_path(&b_dir)).unwrap()).unwrap();
    let endpoint = std::path::PathBuf::from(pointer["path"].as_str().unwrap());
    let mut c = Stream::connect(&endpoint, T).await.unwrap();
    c.send(&json!({"id": "h", "op": "hello", "params": {"versions": [1], "client": "cli", "client_version": "0.1.0"}}))
        .await
        .unwrap();
    let hello = c.recv(Some(T)).await.unwrap();
    assert_eq!(hello["ok"], true, "{hello:?}");
    c.send(&json!({"id": "s", "op": "connector.stop"}))
        .await
        .unwrap();
    let answer = loop {
        let v = c.recv(Some(T)).await.unwrap();
        if !v.contains_key("progress") {
            break v;
        }
    };
    assert_eq!(answer["ok"], true, "{answer:?}");
    assert_eq!(answer["result"]["stopping"], true, "{answer:?}");
    let ended = tokio::time::timeout(T, wait_for_end(&daemon, std::future::pending::<()>()))
        .await
        .expect("the stop ends the wait");
    assert_eq!(ended, Ended::Stopped);
    daemon.shutdown().await;

    // The runtime lost the task; the next start ends it Interrupted.
    fake.restart(0);
    let daemon = start_b(&b_dir, &fake).await;
    a.until("the task's end", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Failed))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("interrupted"));
    daemon.shutdown().await;
}

/// B's grant lets its connector resubmit an interrupted task by itself
/// (`restart.auto_resubmit_max`); A follows the new attempt as its own
/// local task, linked to the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_resubmits_an_interrupted_task_by_itself_and_a_follows() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("auto-resubmit-b"), scratch("auto-resubmit-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    fake.set_restart_behaviour(RestartBehaviour::Vanish);
    let daemon = start_b(&b_dir, &fake).await;
    let spec = GrantSpec {
        auto_resubmit: 1,
        ..auto_spec()
    };
    daemon.handle().issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| {
        r.grant(&b)
            .unwrap()
            .is_some_and(|g| g.restart.auto_resubmit_max == 1)
    })
    .await;
    let local = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    daemon.kill().await;
    fake.restart(0);
    fake.script(Behaviour::complete_text("done on attempt 2"));
    let daemon = start_b(&b_dir, &fake).await;
    let next = |r: &Requester| {
        r.store()
            .tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.resubmit_of.as_deref() == Some(local.as_str()))
    };
    a.until("the second attempt's result", |r| {
        next(r).is_some_and(|t| t.state == Some(TaskState::Completed))
    })
    .await;
    let old = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(old.state, Some(TaskState::Failed));
    assert_eq!(old.reason.as_deref(), Some("interrupted"));
    assert!(old.resubmitted);
    let new = next(&a.req).unwrap();
    assert_eq!(new.context_id, old.context_id);
    assert_ne!(new.task_id, old.task_id);
    assert_eq!(new.artifacts[0].text.as_deref(), Some("done on attempt 2"));
    // Only one new attempt, and A cannot resubmit the old one again.
    let attempts = a
        .req
        .store()
        .tasks()
        .unwrap()
        .into_iter()
        .filter(|t| t.resubmit_of.as_deref() == Some(local.as_str()))
        .count();
    assert_eq!(attempts, 1);
    assert!(a.req.resubmit_check(&local).is_err());
    assert_eq!(fake.submissions().len(), 2);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connector_restart_mid_task_reattaches_when_the_runtime_kept_it() {
    watchdog();
    Box::pin(restart_mid_task("restart-keep", true, false)).await;
}

fn completed(r: &Requester, local: &str) -> bool {
    r.store()
        .task(local)
        .unwrap()
        .is_some_and(|t| t.state == Some(TaskState::Completed))
}

/// Committed but never acked: the connector dies between its commit and the
/// relay ack. The relay delivers the envelope again after the restart; the
/// connector drops it as a replay and acts on the committed copy once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_between_commit_and_ack_acts_once() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("commit-ack-b"), scratch("commit-ack-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;

    // B holds what it commits; A's request reaches B's receive path (as
    // if delivered) but is never acked at the relay.
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let local = send(&mut a, &b, "Once only");
    let sealed: Value =
        serde_json::from_slice(&a.req.store().outbox_pending().unwrap()[0].bytes).unwrap();
    assert_eq!(
        daemon.handle().receive_envelope(&sealed),
        ReceiveOutcome::Accepted
    );
    daemon.kill().await;

    // After the restart A's push arrives at last; B drops it and acts on
    // the committed one.
    let daemon = start_b(&b_dir, &fake).await;
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert_eq!(fake.submissions().len(), 1);
    daemon.shutdown().await;
}

/// Committed and acked, then the connector dies before acting on it: it is
/// acted on once at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_between_ack_and_dispatch_acts_once_on_restart() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("ack-dispatch-b"), scratch("ack-dispatch-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;

    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let local = send(&mut a, &b, "After the restart");
    a.req.flush(&mut a.client).await.unwrap();
    poll_until("the request committed", Duration::from_millis(20), || {
        !daemon.handle().wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    // Let the ack reach the relay, then die before acting.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.submissions().is_empty());
    daemon.kill().await;

    let daemon = start_b(&b_dir, &fake).await;
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert_eq!(fake.submissions().len(), 1);
    assert!(daemon.handle().wire().pending_inbox().unwrap().is_empty());
    daemon.shutdown().await;
}

/// A skill granted `ask` waits for B: `connector pending` lists it, approve
/// starts it, deny ends it `REJECTED` (`approval_denied`), and B's note on
/// the deny (#407) reaches A as B's status text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_approves_and_denies_ask_skills() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("approve-b"), scratch("approve-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let mut spec = auto_spec();
    spec.skills
        .insert("summarise".into(), batonly_core::grant::SkillPolicy::Ask);
    daemon.handle().issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;

    for approve in [true, false] {
        let local = a
            .req
            .send_task(
                &b,
                &SendTask {
                    text: "Please".into(),
                    skill_id: Some("summarise".into()),
                    ..SendTask::default()
                },
            )
            .unwrap()
            .local_id;
        a.until("AUTH_REQUIRED", |r| {
            r.store()
                .task(&local)
                .unwrap()
                .is_some_and(|t| t.state == Some(TaskState::AuthRequired))
        })
        .await;
        let pending = batonly_connector::daemon::pending_approvals(&b_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].requester, a_id);
        assert_eq!(pending[0].text, "Please");
        let op = if approve { "task.approve" } else { "task.deny" };
        if approve {
            // An approval names the view B was shown.
            let out = submit_command(&b_dir, &json!({"op": op, "task": pending[0].task_id}), T)
                .await
                .unwrap();
            assert!(
                matches!(&out, CommandOutcome::Done(v) if v["reason"] == "view_required" && v["code"] == "view_required"),
                "{out:?}"
            );
        }
        let mut body = json!({"op": op, "task": pending[0].task_id, "view": pending[0].view});
        if !approve {
            body["note"] = json!(" Not this week, sorry. ");
        }
        let out = submit_command(&b_dir, &body, T).await.unwrap();
        let CommandOutcome::Done(v) = out else {
            panic!("not run")
        };
        assert_eq!(v["ok"], true, "{v}");
        let want = if approve {
            TaskState::Completed
        } else {
            TaskState::Rejected
        };
        a.until("the decision", |r| {
            r.store()
                .task(&local)
                .unwrap()
                .is_some_and(|t| t.state == Some(want))
        })
        .await;
        if !approve {
            let view = a.req.store().task(&local).unwrap().unwrap();
            assert_eq!(view.reason.as_deref(), Some("approval_denied"));
            assert_eq!(
                view.status_message.as_deref(),
                Some("Not this week, sorry.")
            );
        }
    }
    assert_eq!(fake.submissions().len(), 1, "only the approved task ran");
    // A second decision on a finished task is refused.
    let out = submit_command(&b_dir, &json!({"op": "task.approve", "task": "nope"}), T)
        .await
        .unwrap();
    assert!(matches!(out, CommandOutcome::Done(v) if v["ok"] == false));
    daemon.shutdown().await;
}

/// C19 follow-up (PR 1584's untested gate): once a restart for the
/// owner's skills is decided, B's approval of a waiting card is refused at
/// once (`command_failed`, "approve it again in a moment") and the card
/// keeps waiting for the yes; a new card waits in the durable inbox and
/// never reaches the runtime. The next run acts on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skills_restart_holds_new_cards_and_approvals_for_the_next_run() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("skills-gate-b"), scratch("skills-gate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let mut spec = auto_spec();
    spec.skills
        .insert("summarise".into(), batonly_core::grant::SkillPolicy::Ask);
    // Plain questions start at once: the card that waits for the restart.
    spec.plain_chat = Some(batonly_core::grant::SkillPolicy::Auto);
    daemon.handle().issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let send = |a: &mut A, skill: Option<&str>| {
        a.req
            .send_task(
                &b,
                &SendTask {
                    text: "Please".into(),
                    skill_id: skill.map(str::to_owned),
                    ..SendTask::default()
                },
            )
            .unwrap()
            .local_id
    };
    let state_is = |local: &str, want: TaskState| {
        let local = local.to_owned();
        move |r: &Requester| {
            r.store()
                .task(&local)
                .unwrap()
                .is_some_and(|t| t.state == Some(want))
        }
    };
    let asked = send(&mut a, Some("summarise"));
    a.until("AUTH_REQUIRED", state_is(&asked, TaskState::AuthRequired))
        .await;
    let pending = batonly_connector::daemon::pending_approvals(&b_dir).unwrap();
    assert_eq!(pending.len(), 1);
    let approve =
        json!({"op": "task.approve", "task": pending[0].task_id, "view": pending[0].view});

    // A card waiting for B's yes is not with the agent: the restart is
    // decided.
    // The card's admission may still hold the gate for a moment.
    let deadline = tokio::time::Instant::now() + T;
    while !daemon.handle().decide_skills_restart() {
        assert!(tokio::time::Instant::now() < deadline, "never decided");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let out = submit_command(&b_dir, &approve, T).await.unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("not run: {out:?}")
    };
    assert_eq!(v["code"], "command_failed", "{v}");
    assert!(
        v["error"]
            .as_str()
            .is_some_and(|m| m.contains("approve it again in a moment")),
        "{v}"
    );
    // A new card waits: nothing reaches the runtime, and the first still
    // waits for the yes.
    let plain = send(&mut a, None);
    // B holds it in its inbox, then still does after a while.
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    let in_inbox = || {
        wire.pending_inbox()
            .unwrap()
            .iter()
            .any(|r| r.kind == "a2a.request")
    };
    a.until("the card in B's inbox", |_| in_inbox()).await;
    let end = tokio::time::Instant::now() + Duration::from_secs(1);
    a.until("time to pass", |_| tokio::time::Instant::now() >= end)
        .await;
    assert!(in_inbox(), "the card left the inbox");
    assert!(fake.submissions().is_empty(), "a card reached the runtime");
    assert_eq!(
        batonly_connector::daemon::pending_approvals(&b_dir)
            .unwrap()
            .len(),
        1
    );
    assert!(
        daemon
            .handle()
            .orchestrator()
            .store()
            .task(&pending[0].task_id)
            .unwrap()
            .is_some_and(|t| t.state == batonly_core::a2a::TaskState::AuthRequired)
    );

    // The next run: the waiting card is acted on, and the approval goes
    // through.
    daemon.shutdown().await;
    let daemon = start_b(&b_dir, &fake).await;
    a.until(
        "the held card COMPLETED",
        state_is(&plain, TaskState::Completed),
    )
    .await;
    let out = submit_command(&b_dir, &approve, T).await.unwrap();
    assert!(
        matches!(&out, CommandOutcome::Done(v) if v["ok"] == true),
        "{out:?}"
    );
    a.until(
        "the approved card COMPLETED",
        state_is(&asked, TaskState::Completed),
    )
    .await;
    assert_eq!(fake.submissions().len(), 2);
    daemon.shutdown().await;
}

/// Under a skill granted `ask`, A's answer to the agent's question waits
/// for B like the task did: `pending_approvals` lists it as an answer with
/// its parts, and the runtime gets it only once B approves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_under_ask_waits_for_b_and_is_listed_with_its_parts() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("answer-b"), scratch("answer-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::AskInput {
        after_polls: 0,
        question: "Anyone else?".into(),
    });
    let daemon = start_b(&b_dir, &fake).await;
    let mut spec = auto_spec();
    spec.skills
        .insert("summarise".into(), batonly_core::grant::SkillPolicy::Ask);
    daemon.handle().issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local_id = a
        .req
        .send_task(
            &b,
            &SendTask {
                text: "Send the summary".into(),
                skill_id: Some("summarise".into()),
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id;
    let local = &local_id;
    let approve = |task: String, view: String| {
        let b_dir = b_dir.clone();
        async move {
            let out = submit_command(
                &b_dir,
                &json!({"op": "task.approve", "task": task, "view": view}),
                T,
            )
            .await
            .unwrap();
            let CommandOutcome::Done(v) = out else {
                panic!("not run")
            };
            assert_eq!(v["ok"], true, "{v}");
        }
    };
    let state_is = |want: TaskState| {
        move |r: &Requester| {
            r.store()
                .task(local)
                .unwrap()
                .is_some_and(|t| t.state == Some(want))
        }
    };
    a.until("AUTH_REQUIRED", state_is(TaskState::AuthRequired))
        .await;
    let pending = batonly_connector::daemon::pending_approvals(&b_dir).unwrap();
    assert_eq!(
        pending[0].kind,
        batonly_connector::daemon::ApprovalKind::TaskStart
    );
    approve(pending[0].task_id.clone(), pending[0].view.clone()).await;
    a.until("INPUT_REQUIRED", state_is(TaskState::InputRequired))
        .await;

    a.req.answer_task(local, "Also copy Dana").unwrap();
    a.until("the answer waits for B", state_is(TaskState::AuthRequired))
        .await;
    let pending = batonly_connector::daemon::pending_approvals(&b_dir).unwrap();
    assert_eq!(pending.len(), 1);
    let p = &pending[0];
    assert_eq!(p.kind, batonly_connector::daemon::ApprovalKind::Answer);
    // With the agent's question it answers (desktop-NEW-2).
    assert_eq!(
        p.text,
        "⟨agent's question⟩\nAnyone else?\n⟨answer⟩\nAlso copy Dana"
    );
    assert_eq!(p.context.len(), 1);
    assert_eq!(
        p.context[0].from,
        batonly_connector::daemon::PartFrom::Agent
    );
    assert!(
        matches!(&p.parts[..], [batonly_connector::daemon::ApprovalPart::Text { text, .. }] if text == "Also copy Dana"),
        "{:?}",
        p.parts
    );
    assert!(p.ready && p.deadline.is_some());
    let json = serde_json::to_value(p).unwrap();
    assert_eq!(json["kind"], "answer");
    assert_eq!(json["parts"][0]["type"], "text");
    assert_eq!(json["context"][0]["from"], "agent");
    assert_eq!(fake.submissions().len(), 1, "the answer waits for B");

    approve(p.task_id.clone(), p.view.clone()).await;
    a.until("COMPLETED", state_is(TaskState::Completed)).await;
    let subs = fake.submissions();
    assert_eq!(subs.len(), 2);
    // A's answer, after the connector's chosen-skill line (#427).
    assert!(subs[1].message.parts.iter().any(|p| {
        p.text
            .as_deref()
            .is_some_and(|t| t.contains("Also copy Dana"))
    }));
    daemon.shutdown().await;
}

/// A by-`messageId` cancel that overtook its `SendMessage` is applied when the
/// `SendMessage` arrives (spec Q2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_that_overtakes_its_send_is_applied_on_arrival() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("overtake-b"), scratch("overtake-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;

    // A sends and cancels before B answered (by messageId); the cancel
    // reaches B first.
    let local = send(&mut a, &b, "Never mind");
    a.req.cancel_task(&local).unwrap();
    let out = a.req.store().outbox_pending().unwrap();
    assert_eq!(out.len(), 2);
    let env = |i: usize| serde_json::from_slice::<Value>(&out[i].bytes).unwrap();
    let (send_env, cancel_env) = if out[0].seq < out[1].seq {
        (env(0), env(1))
    } else {
        (env(1), env(0))
    };
    assert_eq!(h.receive_envelope(&cancel_env), ReceiveOutcome::Accepted);
    // The cancel is remembered when its row has run, not when it is accepted:
    // wait for that (not for a time) before the send it is meant to precede.
    until_b("the cancel is remembered", || {
        h.wire().meta_prefixed("cancel_pending/").unwrap().len() == 1
    })
    .await;
    assert_eq!(h.receive_envelope(&send_env), ReceiveOutcome::Accepted);

    // A's own pushes arrive later and are replays; A sees CANCELED.
    a.until("CANCELED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Canceled))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("canceled_by_requester"));
    // Admitted straight to CANCELED: the runtime never saw it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.submissions().is_empty(), "{:?}", fake.submissions());
    // The remembered cancel was used up.
    assert_eq!(h.wire().meta_prefixed("cancel_pending/").unwrap().len(), 0);
    daemon.shutdown().await;
}

/// The connector and A's side refuse to share a data directory, and a
/// payload type the connector does not act on is neither committed nor
/// acked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_role_per_data_directory_and_unhandled_payloads_are_acked() {
    use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
    watchdog();

    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("roles-b"), scratch("roles-a"));
    let (b, _) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    // `batonly task` on the connector's directory is refused.
    let err = Requester::open(&b_dir).unwrap_err().to_string();
    assert!(err.contains("sharing already uses"), "{err}");

    // A's side holds its directory: a connector cannot start there.
    let req = Requester::open(&a_dir).unwrap();
    let mut o = DaemonOptions::new(a_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    let err = Daemon::start(o).unwrap_err().to_string();
    assert!(err.contains("batonly task"), "{err}");
    // Nor can a second `batonly task`.
    assert!(Requester::open(&a_dir).is_err());
    drop(req);

    // An a2a.event sent to B (a type B never acts on) is committed and
    // acked anyway, so it cannot hold the relay's push window.
    let a_dd = DataDir::new(&a_dir);
    let (a_ident, _) = a_dd.identity(Timestamp::now()).unwrap();
    let rec = a_dd.load_peer(&b).unwrap().unwrap().record;
    let now = Timestamp::now();
    let env = seal_payload(
        &SealParams {
            sender: &a_ident.device,
            to: &b,
            recipient_enc_pk: &rec.enc_pk(),
            id: new_envelope_id(now).unwrap(),
            ts: u64::try_from(now.unix_millis()).unwrap(),
            ttl: 3600,
        },
        &Payload::new(900, "a2a.event", serde_json::Map::new()),
    )
    .unwrap()
    .to_value();
    let h = daemon.handle();
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    assert_eq!(
        h.receive_envelope(&env),
        ReceiveOutcome::Dropped(ErrorCode::Replay)
    );
    daemon.shutdown().await;
}

/// A revision that stops sharing an agent lists it in `card.update`'s
/// `removed`, and A drops that agent's card.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_that_drops_an_agent_removes_its_card() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("removed-b"), scratch("removed-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut two = agents();
    let mut other = two[0].clone();
    other.id = "writer".into();
    two.push(other);
    let mut o = DaemonOptions::new(b_dir.clone(), two, Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("two cards", |r| r.cards(&b).unwrap().len() == 2)
        .await;

    let spec = GrantSpec {
        agents: vec!["research".into()],
        ..auto_spec()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    a.until("one card", |r| {
        r.grant(&b).unwrap().is_some_and(|g| g.revision == 2) && r.cards(&b).unwrap().len() == 1
    })
    .await;
    let kinds = h.wire().sent_kinds(&a_id).unwrap();
    let issue = kinds.iter().rposition(|k| k == "grant.issue").unwrap();
    let cards = kinds.iter().rposition(|k| k == "card.update").unwrap();
    assert!(
        issue < cards,
        "grant.issue goes before card.update: {kinds:?}"
    );
    daemon.shutdown().await;
}

/// #427: B's skill approvals take effect at a restart. A start compares
/// each live grant's cards (skills, `runs_in`) with the ones last sent and
/// sends `card.update` when they differ; an unchanged restart sends none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_with_changed_skills_sends_new_cards() {
    use std::collections::BTreeMap;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("skills-b"), scratch("skills-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut with_tone = agents();
    with_tone[0].skills.push(SkillSpec {
        id: "tone".into(),
        name: None,
        description: None,
        tags: vec![],
    });
    let start = |runs: BTreeMap<String, Vec<String>>| {
        let mut o = DaemonOptions::new(b_dir.clone(), with_tone.clone(), Arc::new(fake.clone()));
        o.tick = Duration::from_millis(100);
        o.skill_runs_in = Some(BTreeMap::from([("research".to_owned(), runs)]));
        o
    };
    let card_updates = |h: &batonly_connector::daemon::DaemonHandle| {
        h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .iter()
            .filter(|k| *k == "card.update")
            .count()
    };
    let skills_of = |r: &Requester| -> Vec<String> {
        r.cards(&b)
            .unwrap()
            .iter()
            .flat_map(|c| c["skills"].as_array().cloned().unwrap_or_default())
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect()
    };

    // No skill loads yet: the card lists none.
    let daemon = Daemon::start(start(BTreeMap::new())).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    daemon
        .handle()
        .issue_tied(&a_id, &GrantSpec::default())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| r.cards(&b).unwrap().len() == 1)
        .await;
    assert_eq!(skills_of(&a.req), Vec::<String>::new());
    daemon.shutdown().await;

    // B approved `tone`; at the restart A gets a new card with it.
    let runs = BTreeMap::from([("tone".to_owned(), vec!["chat".to_owned()])]);
    let daemon = Daemon::start(start(runs.clone())).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    a.until("the card with tone", |r| skills_of(r) == ["tone"])
        .await;
    let sent = card_updates(&daemon.handle());
    daemon.shutdown().await;

    // Nothing changed: no card.update at this start.
    let daemon = Daemon::start(start(runs)).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        card_updates(&daemon.handle()),
        sent,
        "an unchanged restart sent cards"
    );
    daemon.shutdown().await;
}

/// More junk than the relay's push window (32 unacked deliveries) from a
/// paired peer, of types the receiver never acts on, must not stop delivery:
/// B and A each ack them, and a real task still gets through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn junk_beyond_the_push_window_does_not_stall_delivery() {
    use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
    watchdog();

    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("junk-b"), scratch("junk-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;

    // A to B: 40 envelopes of types B never acts on, through the relay.
    let a_dd = DataDir::new(&a_dir);
    let (a_ident, _) = a_dd.identity(Timestamp::now()).unwrap();
    let rec = a_dd.load_peer(&b).unwrap().unwrap().record;
    for (i, kind) in ["a2a.event", "grant.issue", "pair.confirm", "usage.record"]
        .iter()
        .cycle()
        .take(40)
        .enumerate()
    {
        let now = Timestamp::now();
        let env = seal_payload(
            &SealParams {
                sender: &a_ident.device,
                to: &b,
                recipient_enc_pk: &rec.enc_pk(),
                id: new_envelope_id(now).unwrap(),
                ts: u64::try_from(now.unix_millis()).unwrap(),
                ttl: 3600,
            },
            &Payload::new(10_000 + i as u64, *kind, serde_json::Map::new()),
        )
        .unwrap()
        .to_value();
        a.client.push(&env, None).await.unwrap();
    }
    // B to A: 40 of types A never acts on.
    // Not `pair.remove`: A unpairs on that (#15).
    for kind in ["a2a.request", "card.list", "usage.record", "pair.confirm"]
        .iter()
        .cycle()
        .take(40)
    {
        assert!(h.send_raw(&a_id, kind, serde_json::Map::new()));
    }

    // A real task still goes through both ways.
    let local = send(&mut a, &b, "Still there?");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert_eq!(fake.submissions().len(), 1);
    daemon.shutdown().await;
}

/// A relay with the memory blob backend (#12).
async fn relay_with_blobs() -> Relay {
    let mut c = batonly_relay::config::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        relay_id: "127.0.0.1".to_owned(),
        ..batonly_relay::config::Config::default()
    };
    c.timeouts.sweep_ms = 3_600_000;
    c.timeouts.shutdown_grace_ms = 2_000;
    c.blobs.backend = batonly_relay::config::BlobBackend::Memory;
    let running = batonly_relay::start(
        c,
        Arc::new(MemoryMailbox::new()),
        Arc::new(batonly_relay_client::clock::SystemClock),
    )
    .await
    .unwrap();
    Relay { running }
}

/// Files both ways through the relay blob store: A attaches a file, which
/// B's connector downloads, decrypts and hands to the runtime; the runtime's
/// binary result goes back to A as a blob, which A downloads and checks; a
/// `GetTask` makes B upload the result again under a new ID.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_round_trip_through_the_relay_blob_store() {
    use base64::Engine as _;
    use batonly_client::blobs;
    use batonly_core::a2a::{Artifact, Part};
    watchdog();

    let relay = relay_with_blobs().await;
    let (b_dir, a_dir) = (scratch("files-b"), scratch("files-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // The runtime answers with text and a 300 KiB binary file.
    let result: Vec<u8> = (0..300 * 1024).map(|i: u32| (i * 7 % 251) as u8).collect();
    fake.script(Behaviour::Complete {
        after_polls: 1,
        artifacts: vec![Artifact {
            artifact_id: "report".into(),
            name: Some("report".into()),
            description: None,
            parts: vec![
                Part::text("Here is the chart."),
                Part {
                    raw: Some(base64::engine::general_purpose::STANDARD.encode(&result)),
                    filename: Some("chart.bin".into()),
                    media_type: Some("application/octet-stream".into()),
                    ..Part::default()
                },
            ],
            metadata: None,
            extensions: Vec::new(),
        }],
    });
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    // Every GetTask refreshes, as if the upload were about to expire.
    o.blob_refresh_margin = Some(Duration::from_hours(720));
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    // The card says files are accepted.
    let (max, _types) = a.req.file_limits(&b, "research").unwrap().unwrap();
    assert!(max >= 1024 * 1024);

    // A uploads its file, readable by B only, and sends the task.
    let notes = a_dir.join("notes.txt");
    std::fs::write(&notes, "Quarterly numbers: 1, 2, 3.\n").unwrap();
    let picked = batonly_client::files::describe(&[notes.display().to_string()]).unwrap();
    let url = a.req.relay_for(&b).unwrap();
    let A { req, client } = a;
    let (client, sent) = blobs::upload(client, &url, &b, &picked, max).await;
    let mut a = A { req, client };
    let sent = sent.unwrap();
    assert_eq!(sent[0].media_type, "text/plain");
    let local = a
        .req
        .send_task(
            &b,
            &SendTask {
                text: "Chart these.".into(),
                files: sent,
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id;
    a.until("COMPLETED", |r| completed(r, &local)).await;

    // B's runtime got the file, decrypted and checked, without the key.
    let subs = fake.submissions();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].files.len(), 1);
    assert_eq!(subs[0].files[0].filename.as_deref(), Some("notes.txt"));
    assert_eq!(&*subs[0].files[0].bytes, b"Quarterly numbers: 1, 2, 3.\n");
    assert!(subs[0].message.parts.iter().all(|p| !p.is_blob_ref()));

    // A sees the text inline and the file by reference, and downloads it.
    let view = a.req.store().task(&local).unwrap().unwrap();
    let file = view
        .artifacts
        .iter()
        .find(|x| x.name == "chart.bin")
        .expect("the file artifact");
    assert_eq!(file.size, result.len() as u64);
    assert!(file.text.is_none());
    let files = a.req.result_files(&local).unwrap();
    assert_eq!(files.len(), 1);
    let first_id = files[0].blob.id.clone();
    let A { req, client } = a;
    let (client, got) = blobs::download(client, &url, &files, &a_dir.join("downloads"), |f| {
        f.name.clone()
    })
    .await;
    let mut a = A { req, client };
    assert_eq!(std::fs::read(got[0].clone().unwrap()).unwrap(), result);

    // GetTask: B uploads the result again under a new ID and key.
    a.req.refresh_task(&local).unwrap();
    a.until("a fresh reference", |r| {
        r.result_files(&local).unwrap()[0].blob.id != first_id
    })
    .await;
    let files = a.req.result_files(&local).unwrap();
    let A { req, client } = a;
    let (client, got) = blobs::download(client, &url, &files, &a_dir.join("again"), |f| {
        f.name.clone()
    })
    .await;
    let a = A { req, client };
    assert_eq!(std::fs::read(got[0].clone().unwrap()).unwrap(), result);
    // B keeps the plaintext for refreshes, owner-only.
    let kept = b_dir.join("connector").join("blobs");
    assert!(std::fs::read_dir(&kept).unwrap().count() >= 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    // A deletes the file it uploaded once the task is over.
    let ids = a.req.uploaded_blobs(&local).unwrap();
    assert_eq!(ids.len(), 1);
    let A { client, .. } = a;
    let client = blobs::delete(client, &url, &ids).await;
    client.close().await;
    daemon.shutdown().await;
}

/// RL-09 through the daemon: with `blob_origins` set (here a storage
/// origin that is not the relay), B's connector refuses the relay's blob
/// URL on its own host, so the task fails and the runtime never sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_connector_refuses_blob_urls_on_another_origin() {
    use batonly_client::blobs;
    watchdog();

    let relay = relay_with_blobs().await;
    let (b_dir, a_dir) = (scratch("pinned-b"), scratch("pinned-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Complete {
        after_polls: 1,
        artifacts: Vec::new(),
    });
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    // Padded as a hand-edited file might have it; still a pin.
    o.blob_origins = vec![" https://bucket.example\n".to_owned()];
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    daemon_e2e_1634::until_grant_and_card(&mut a, &daemon, &b).await;
    let (max, _types) = a.req.file_limits(&b, "research").unwrap().unwrap();
    let notes = a_dir.join("notes.txt");
    std::fs::write(&notes, "Quarterly numbers: 1, 2, 3.\n").unwrap();
    let picked = batonly_client::files::describe(&[notes.display().to_string()]).unwrap();
    let url = a.req.relay_for(&b).unwrap();
    let A { req, client } = a;
    // A is unpinned: its upload to the relay's own store goes through.
    let (client, sent) = blobs::upload(client, &url, &b, &picked, max).await;
    let mut a = A { req, client };
    let local = a
        .req
        .send_task(
            &b,
            &SendTask {
                text: "Chart these.".into(),
                files: sent.unwrap(),
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id;
    a.until("FAILED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Failed))
    })
    .await;
    assert!(
        fake.submissions().is_empty(),
        "the file was fetched unpinned"
    );
    let A { client, .. } = a;
    client.close().await;
    daemon.shutdown().await;
}

/// Set in the child process [`a_pinned_app_refuses_blob_urls_elsewhere`]
/// starts: [`pinned_upload_child`] runs only there.
const PINNED_UPLOAD_CHILD: &str = "BATONLY_E2E_PINNED_UPLOAD_CHILD";
/// What [`pinned_upload_child`] prints once its upload was refused.
const PINNED_UPLOAD_REFUSED: &str = "pinned upload refused as expected";

/// RL-09 on A's side, through the real upload path: with
/// `BATONLY_BLOB_ORIGINS` set (padded, as a shell might leave it) to an
/// origin that is not the relay's, A's upload to the relay's own blob store
/// is refused. The variable is set only in a child process (this test
/// binary again, running [`pinned_upload_child`]), so no other test sees it.
#[test]
fn a_pinned_app_refuses_blob_urls_elsewhere() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "pinned_upload_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PINNED_UPLOAD_CHILD, "1")
        .env(
            batonly_client::blobs::BLOB_ORIGINS_ENV,
            " https://bucket.example\n",
        )
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains(PINNED_UPLOAD_REFUSED),
        "{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Not a test of its own: the child of
/// [`a_pinned_app_refuses_blob_urls_elsewhere`]; a no-op elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pinned_upload_child() {
    use batonly_client::blobs;
    if std::env::var_os(PINNED_UPLOAD_CHILD).is_none() {
        return;
    }
    watchdog();
    let relay = relay_with_blobs().await;
    let (b_dir, a_dir) = (scratch("pin-env-b"), scratch("pin-env-a"));
    let (b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let req = Requester::open(&a_dir).unwrap();
    let url = req.relay_for(&b).unwrap();
    let client = req.connect(&url).await.unwrap();
    let notes = a_dir.join("notes.txt");
    std::fs::write(&notes, "Quarterly numbers.\n").unwrap();
    let picked = batonly_client::files::describe(&[notes.display().to_string()]).unwrap();
    let (client, sent) = blobs::upload(client, &url, &b, &picked, 1024 * 1024).await;
    let e = sent.expect_err("the relay's own blob URL is not a pinned origin");
    assert!(e.contains("origin not allowed"), "{e}");
    client.close().await;
    println!("{PINNED_UPLOAD_REFUSED}");
}

/// The OpenClaw adapter behind the daemon, against the fake gateway and an
/// isolated OpenClaw config in a temporary folder (never `~/.openclaw`): the
/// requester is provisioned on its first task (a token in the config,
/// written through the operator CLI stand-in), and A's text file reaches the
/// agent inline.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn openclaw_provisions_the_peer_on_its_first_task_through_the_daemon() {
    use batonly_client::blobs;
    use batonly_connector::runtime::openclaw::{OpenClawAdapter, peer_name};
    watchdog();

    let relay = relay_with_blobs().await;
    let (b_dir, a_dir) = (scratch("oc-b"), scratch("oc-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    // The isolated OpenClaw install: its own config and workspace root.
    let oc_scratch = scratch("oc-install");
    let oc_dir = std::fs::canonicalize(&oc_scratch).unwrap();
    std::fs::create_dir_all(oc_dir.join("ws-main")).unwrap();
    let config_path = oc_dir.join("openclaw.json");
    // `heartbeat.agentId` is what OpenClaw's write pins when the shared
    // entry makes the roster multi-agent (#183); the fake does not pin it.
    std::fs::write(
        &config_path,
        json!({"agents": {"ownership": "explicit",
                          "defaults": {"systemAgent": {"agentId": "main"}, "heartbeat": {"agentId": "main"}},
                          "entries": {"main": {"workspace": oc_dir.join("ws-main")}}}})
        .to_string(),
    )
    .unwrap();
    let oc = openclaw_fake::FakeOpenClaw::start("research").await;
    let control = openclaw_fake::FakeControl::new(&oc, &config_path);
    let mut cfg = openclaw_fake::adapter_config(
        &oc.url,
        "research",
        config_path.clone(),
        &oc_dir,
        oc_dir.join("journal.sqlite"),
    );
    cfg.poll_initial = Duration::from_millis(5);
    cfg.poll_max = Duration::from_millis(20);
    cfg.settle = Duration::ZERO;
    let adapter = OpenClawAdapter::start(cfg, control.clone()).await.unwrap();
    batonly_connector::daemon::wait_runtime_ready(&adapter, T)
        .await
        .unwrap();
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(adapter));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let name = peer_name(&a_id);
    assert!(
        !oc.lock().peers.contains_key(&name),
        "OpenClaw peers are provisioned on the first task, not at grant time"
    );
    let mut a = A::open(&a_dir).await;
    a.until("the card", |r| !r.cards(&b).unwrap().is_empty())
        .await;
    let (max, types) = a.req.file_limits(&b, "research").unwrap().unwrap();
    assert_eq!(types, batonly_connector::runtime::files::media_types());
    // Mode 1 without `[files] mode1_file_turns`: what fits inline.
    assert_eq!(
        max,
        batonly_connector::runtime::openclaw::MAX_INLINE_TEXT_BYTES as u64
    );
    let notes = a_dir.join("notes.md");
    std::fs::write(&notes, "# Notes\nThree things.\n").unwrap();
    let picked = batonly_client::files::describe(&[notes.display().to_string()]).unwrap();
    let url = a.req.relay_for(&b).unwrap();
    let A { req, client } = a;
    let (client, sent) = blobs::upload(client, &url, &b, &picked, max).await;
    let mut a = A { req, client };
    let local = a
        .req
        .send_task(
            &b,
            &SendTask {
                text: "Summarise".into(),
                files: sent.unwrap(),
                ..SendTask::default()
            },
        )
        .unwrap()
        .local_id;
    a.until("COMPLETED", |r| completed(r, &local)).await;
    // Provisioned: the peer's token is in the isolated config and the
    // gateway accepted it.
    assert!(oc.lock().peers.contains_key(&name));
    assert!(
        std::fs::read_to_string(&config_path)
            .unwrap()
            .contains(&name)
    );
    let text = oc
        .lock()
        .tasks
        .values()
        .find(|t| t.peer == name)
        .expect("a task")
        .text
        .clone();
    assert!(
        text.contains("Three things."),
        "the file went inline: {text}"
    );
    daemon.shutdown().await;
}

/// `serve` stops the runtime on every way out: a lockdown refusal (at
/// once), a stop asked for during the wait, and a normal stop. A runtime
/// that never gets ready is no way out any more (Tess, 16 Dec: the connector
/// exited after 180 s, status 2, and restarted every 3 to 4 minutes while
/// the OpenClaw gateway was down): `serve` keeps waiting, past many times
/// its saying interval, until it is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::items_after_statements)]
async fn serve_stops_the_runtime_on_every_exit() {
    use batonly_connector::daemon::serve;
    use batonly_connector::runtime::{LOCKDOWN_PREFIX, Readiness, RuntimeAdapter};
    watchdog();

    let dir = scratch("serve-b");
    let opts = |fake: &FakeAdapter| {
        let mut o = DaemonOptions::new(dir.clone(), agents(), Arc::new(fake.clone()));
        o.tick = Duration::from_millis(100);
        o
    };
    // Never ready: no error after any wait; it keeps waiting (here three
    // times its 1 s saying interval, the old give-up time) until stopped,
    // and the runtime is stopped then.
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_unavailable(true);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn({
        let (fake, o) = (fake.clone(), opts(&fake));
        async move {
            serve(Arc::new(fake), o, Duration::from_secs(1), async move {
                let _ = stopped.await;
            })
            .await
        }
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !serving.is_finished(),
        "serve gave up while the runtime was down"
    );
    assert_eq!(fake.stops(), 0);
    stop.send(()).unwrap();
    tokio::time::timeout(T, serving)
        .await
        .expect("stops when asked")
        .unwrap()
        .unwrap();
    assert_eq!(fake.stops(), 1);

    // Stopped while waiting.
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_unavailable(true);
    serve(
        Arc::new(fake.clone()),
        opts(&fake),
        Duration::from_secs(60),
        tokio::time::sleep(Duration::from_millis(300)),
    )
    .await
    .unwrap();
    assert_eq!(fake.stops(), 1);

    // A lockdown refusal fails at once.
    struct Refused(FakeAdapter);
    #[async_trait::async_trait]
    impl RuntimeAdapter for Refused {
        fn info(&self) -> batonly_connector::runtime::RuntimeInfo {
            self.0.info()
        }
        fn capabilities(&self) -> AdapterCapabilities {
            self.0.capabilities()
        }
        async fn readiness(&self) -> Readiness {
            Readiness::Unavailable(format!("{LOCKDOWN_PREFIX}web is enabled"))
        }
        async fn submit(
            &self,
            s: batonly_connector::runtime::RuntimeSubmission,
        ) -> Result<
            batonly_connector::runtime::RuntimeHandle,
            batonly_connector::runtime::AdapterError,
        > {
            self.0.submit(s).await
        }
        async fn status(
            &self,
            h: &batonly_connector::runtime::RuntimeHandle,
        ) -> Result<
            batonly_connector::runtime::RuntimeUpdate,
            batonly_connector::runtime::AdapterError,
        > {
            self.0.status(h).await
        }
        async fn cancel(
            &self,
            h: &batonly_connector::runtime::RuntimeHandle,
        ) -> Result<
            batonly_connector::runtime::CancelOutcome,
            batonly_connector::runtime::AdapterError,
        > {
            self.0.cancel(h).await
        }
        async fn stop(&self) {
            self.0.stop().await;
        }
    }
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let started = std::time::Instant::now();
    let err = serve(
        Arc::new(Refused(fake.clone())),
        opts(&fake),
        Duration::from_secs(60),
        std::future::pending(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("refused"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(fake.stops(), 1);

    // A normal run, then a stop.
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    serve(
        Arc::new(fake.clone()),
        opts(&fake),
        Duration::from_secs(10),
        tokio::time::sleep(Duration::from_millis(500)),
    )
    .await
    .unwrap();
    assert_eq!(fake.stops(), 1);
}

/// C87 (#1772, Tess, Linux): with a shared agent (no copies) and the
/// OpenClaw gateway down when the connector starts, `serve` stays up waiting
/// (PR 1828) and the status surface shows the waiting line from the check's
/// threshold until the gateway answers, then goes back to normal by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::items_after_statements)]
async fn the_waiting_line_shows_while_the_gateway_is_down_at_start_for_a_shared_agent() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use batonly_connector::daemon::{Ended, gateway_not_answering, serve};
    use batonly_connector::runtime::{
        AdapterCapabilities, AdapterError, CancelOutcome, GATEWAY_NOT_REACHABLE, Readiness,
        RuntimeAdapter, RuntimeHandle, RuntimeInfo, RuntimeSubmission, RuntimeUpdate,
    };
    watchdog();

    let dir = scratch("gateway-down-b");
    // A runtime that answers "gateway not reachable" while `down` is set and
    // is ready otherwise: the status board then marks the gateway code.
    let down = Arc::new(AtomicBool::new(true));
    let inner = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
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
        inner,
        down: Arc::clone(&down),
    });
    let mut o = DaemonOptions::new(dir.clone(), agents(), Arc::clone(&adapter));
    o.tick = Duration::from_millis(100);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        serve(adapter, o, Duration::from_secs(1), async move {
            let _ = stopped.await;
        })
        .await
    });
    // The process stays up far past the old 180 s give-up (its 1 s saying
    // interval has passed many times): still waiting, not exited.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !serving.is_finished(),
        "serve gave up while the gateway was down"
    );
    // The status surface shows the waiting line once the gateway has not
    // answered for the check's threshold (25 s), with the no-copies form.
    poll_until("the waiting record", Duration::from_millis(250), || {
        gateway_not_answering(&dir) == Some(false)
    })
    .await;
    // The gateway answers: the line goes back to normal by itself.
    down.store(false, Ordering::SeqCst);
    poll_until("the record gone", Duration::from_millis(250), || {
        gateway_not_answering(&dir).is_none()
    })
    .await;
    assert!(
        !serving.is_finished(),
        "still running once the gateway answered"
    );
    stop.send(()).unwrap();
    let ended = tokio::time::timeout(T, serving)
        .await
        .expect("stops when asked")
        .unwrap();
    assert!(matches!(ended, Ok(Ended::Stopped)), "{ended:?}");
}

/// Issuing a grant provisions the requester on the runtime first (Hermes
/// mints its token there).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_provisions_the_runtime_peer() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("prov-b"), scratch("prov-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    assert_eq!(fake.provisioned_peers(), [a_id]);
    daemon.shutdown().await;
}

/// Audit CN-10: a peer whose current grant's stored row does not parse can
/// be granted again, and revoked, as far as that grant can be
/// identified; the row is set aside each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_grant_can_be_replaced_and_revoked() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("unreadable-b"), scratch("unreadable-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let spoil = |id: &batonly_core::types::Uuid7| {
        let conn =
            rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite")).unwrap();
        let n = conn
            .execute(
                "UPDATE grants SET doc = '{' WHERE grant_id = ?1",
                [id.as_str()],
            )
            .unwrap();
        assert_eq!(n, 1);
    };
    let first = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    spoil(&first.grant_id);
    assert!(h.grant_for(&a_id).is_err());
    // B's CLI can tell, so it says nothing carries over (#430 review).
    assert_eq!(
        batonly_connector::daemon::unreadable_grant(&b_dir, &a_id).unwrap(),
        Some(first.grant_id.clone())
    );
    let set_aside = || -> i64 {
        rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM set_aside WHERE tbl = 'grants'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    // A re-issue built from it before it broke is refused, says why, and
    // leaves it as it is: not set aside.
    let e = h
        .issue_grant(
            &a_id,
            &GrantSpec {
                base_grant_id: Some(first.grant_id.clone()),
                base_revision: Some(1),
                ..auto_spec()
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("can't be read") && !e.contains("revoked"), "{e}");
    assert_eq!(set_aside(), 0);
    assert!(h.grant_for(&a_id).is_err());

    // Issued again as a new grant (expect_new): a new grant, not a new
    // revision of one that can't be read, and the old one is set aside.
    let second = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    assert_eq!(set_aside(), 1);
    assert_eq!(
        batonly_connector::daemon::unreadable_grant(&b_dir, &a_id).unwrap(),
        None
    );
    assert_ne!(second.grant_id, first.grant_id);
    assert_eq!(second.revision, 1);
    assert_eq!(h.grant_for(&a_id).unwrap(), Some(second.clone()));
    assert!(fake.dropped_peers().is_empty(), "the token was kept");

    // Revoked: what can be, with no signed revocation.
    spoil(&second.grant_id);
    let out = submit_command(
        &b_dir,
        &json!({"op": "grant.revoke", "peer": a_id, "reason": "done"}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["unreadable_grant"], json!(second.grant_id), "{v}");
    assert_eq!(v["canceled"], json!([]), "{v}");
    assert_eq!(fake.dropped_peers(), std::slice::from_ref(&a_id));
    assert_eq!(h.grant_for(&a_id).unwrap(), None);
    let conn = rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite")).unwrap();
    let kept: i64 = conn
        .query_row(
            "SELECT count(*) FROM set_aside WHERE tbl = 'grants'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 2);
    daemon.shutdown().await;
}

/// #161: `batonly grant revoke` on a running connector. A revocation that
/// takes longer than the CLI's wait (a slow runtime cancel) is reported as
/// running, never as "not running"; with a long enough wait the CLI gets
/// the outcome, with the task it canceled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_through_the_queue_reports_where_it_stands_and_what_it_canceled() {
    use batonly_connector::daemon::{CommandState, submit_command_observed};
    watchdog();

    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("queue-revoke-b"), scratch("queue-revoke-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_default(Behaviour::Block);
    // Longer than the quiet period before progress is reported (2 s).
    fake.set_cancel_delay(Duration::from_secs(3));
    let daemon = start_b(&b_dir, &fake).await;
    let mut a = A::open(&a_dir).await;
    let revoke = json!({"op": "grant.revoke", "peer": a_id, "reason": "incident"});

    // A short wait ends while the connector is still canceling the task.
    issue_grant_via_cli(&b_dir, &a_id).await;
    a.until("the grant", |r| {
        r.grant(&b)
            .unwrap()
            .is_some_and(|g| g.status == GrantStatus::Active)
    })
    .await;
    let first_grant = a.req.grant(&b).unwrap().unwrap().grant_id;
    let first = send(&mut a, &b, "A long one");
    a.until("WORKING, first task", |r| {
        r.store()
            .task(&first)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    let out = submit_command_observed(&b_dir, &revoke, Duration::from_secs(1), |_| {})
        .await
        .unwrap();
    assert_eq!(out, CommandOutcome::Queued(CommandState::Running));
    // It finishes on its own.
    a.until("CANCELED", |r| {
        r.store()
            .task(&first)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Canceled))
    })
    .await;
    let view = a.req.store().task(&first).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("grant_revoked"));

    // Granted again; this time the CLI waits for the outcome, and hears
    // that the connector is working on it meanwhile.
    issue_grant_via_cli(&b_dir, &a_id).await;
    // The new grant itself: A can still hold the old one as active, the
    // revocation not yet heard (it follows the task's CANCELED). A task
    // sent under it is refused, `grant_revoked`, and never runs (#1347).
    a.until("the new grant", |r| {
        r.grant(&b)
            .unwrap()
            .is_some_and(|g| g.status == GrantStatus::Active && g.grant_id != first_grant)
    })
    .await;
    let second = send(&mut a, &b, "Another long one");
    a.until("WORKING, after the new grant", |r| {
        r.store()
            .task(&second)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    let task_id = a
        .req
        .store()
        .task(&second)
        .unwrap()
        .unwrap()
        .task_id
        .unwrap();
    let mut seen = Vec::new();
    let out = submit_command_observed(&b_dir, &revoke, T, |s| seen.push(s))
        .await
        .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the revocation did not finish: {out:?}")
    };
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["grant"]["status"], "revoked", "{v}");
    assert_eq!(v["canceled"], json!([task_id]), "{v}");
    assert_eq!(seen, vec![CommandState::Running], "progress while it ran");

    // Nothing left to revoke: refused, at once.
    let out = submit_command_observed(&b_dir, &revoke, T, |_| {})
        .await
        .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("{out:?}")
    };
    assert_eq!(v["ok"], false, "{v}");

    // Stopped: "not running", and the command waits for the next start.
    daemon.shutdown().await;
    let out = submit_command_observed(&b_dir, &revoke, Duration::ZERO, |_| {})
        .await
        .unwrap();
    assert_eq!(out, CommandOutcome::Queued(CommandState::NotRunning));
}

/// #161: a connector that holds its lock but does not take commands yet
/// (still starting) is "starting", not "not running".
#[tokio::test]
async fn a_connector_that_is_still_starting_is_not_reported_as_stopped() {
    use batonly_connector::daemon::{CommandState, submit_command};
    watchdog();

    let dir = scratch("queue-starting");
    let dd = DataDir::new(&dir);
    dd.ensure_root().unwrap();
    let _lock = batonly_relay_client::device_dir::lock_file(&dd.daemon_lock_path())
        .unwrap()
        .unwrap();
    let out = submit_command(&dir, &json!({"op": "grant.list"}), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(out, CommandOutcome::Queued(CommandState::Starting));
}

/// A command that panics fails with an error result; the command loop goes
/// on with the next one (PR #202 review).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_that_panics_fails_and_the_loop_goes_on() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("queue-panic-b"), scratch("queue-panic-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");

    let out = submit_command(&b_dir, &json!({"op": "test.panic"}), T)
        .await
        .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the panicking command got no result: {out:?}")
    };
    assert_eq!(v["ok"], false, "{v}");
    // The loop is still there.
    issue_grant_via_cli(&b_dir, &a_id).await;
    daemon.shutdown().await;
}

/// A refusal of a command is one shape with a stable `code`, `reason`
/// mirroring it for old readers, and `params` (errors.md § B command
/// results and errors, #399). Each site that had no code now has one; a
/// code removed from a site fails here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_commands_carry_a_stable_code_mirrored_in_reason() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("codes-b"), scratch("codes-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");

    let cases: Vec<(Value, &str)> = vec![
        // The connector failed running it (a panic).
        (json!({"op": "test.panic"}), "command_failed"),
        (json!({"op": "nope.nothing"}), "unknown_command"),
        (json!({"op": "grant.issue"}), "no_peer_named"),
        (
            json!({"op": "grant.issue", "peer": a_id, "spec": 5}),
            "bad_request",
        ),
        (json!({"op": "task.approve"}), "no_task_named"),
        (json!({"op": "task.deny"}), "no_task_named"),
        (json!({"op": "task.stop"}), "no_task_named"),
        (
            json!({"op": "task.approve", "task": "no-such-task"}),
            "unknown_task",
        ),
        (json!({"op": "peer.remove"}), "no_peer_named"),
        (
            json!({"op": "peer.remove", "peer": a_id}),
            "unpairing_names_no_pin",
        ),
        (json!({"op": "peer.own.set"}), "no_peer_named"),
        (json!({"op": "reverify.start"}), "no_peer_named"),
        (json!({"op": "peer.confirm"}), "no_peer_named"),
        (
            json!({"op": "reverify.respond", "peer": a_id}),
            "no_session_named",
        ),
        (json!({"op": "instance.list"}), "no_copies"),
        (json!({"op": "starter.nope"}), "unknown_command"),
    ];
    for (body, want) in cases {
        let v = queued(&b_dir, body.clone()).await;
        assert_eq!(v["ok"], false, "{body}: {v}");
        assert_eq!(v["code"], want, "{body}: {v}");
        assert_eq!(v["reason"], want, "{body}: `reason` mirrors `code`: {v}");
        assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()), "{v}");
        assert!(v["params"].is_object(), "{body}: {v}");
    }
    // The loop is still there.
    issue_grant_via_cli(&b_dir, &a_id).await;
    daemon.shutdown().await;
}

/// #387 PR E2: a dialog op queued in the file queue without the person's
/// yes (`confirmed: true`, a boolean) is refused `not_confirmed` and
/// changes nothing; with it, it runs. A never op needs none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dialog_op_without_confirmed_is_refused_from_the_file_queue() {
    use batonly_connector::daemon::activity::sharing_paused;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("confirm-b"), scratch("confirm-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    // As a tool built before PR E2, or any process, queues them: as given.
    let raw = |body: Value| {
        let b_dir = b_dir.clone();
        async move {
            match batonly_connector::daemon::submit_command(&b_dir, &body, T)
                .await
                .unwrap()
            {
                CommandOutcome::Done(v) => refusal_shape(v),
                CommandOutcome::Queued(st) => panic!("not run: {st:?}"),
            }
        }
    };

    // A never op: no yes needed.
    let v = raw(json!({"op": "sharing.pause"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(sharing_paused(&b_dir).unwrap().is_some());

    let spec = serde_json::to_value(common::tied(None, auto_spec())).unwrap();
    for confirmed in [None, Some(json!(false)), Some(json!("true"))] {
        for mut body in [
            json!({"op": "sharing.resume"}),
            json!({"op": "grant.issue", "peer": a_id, "spec": spec}),
        ] {
            if let Some(c) = confirmed.clone() {
                body["confirmed"] = c;
            }
            let v = raw(body.clone()).await;
            assert_eq!(v["ok"], false, "{body}: {v}");
            assert_eq!(v["code"], "not_confirmed", "{body}: {v}");
        }
        assert!(sharing_paused(&b_dir).unwrap().is_some(), "still paused");
        assert!(h.grant_for(&a_id).unwrap().is_none(), "no grant");
    }

    // With the yes they run.
    let v = raw(json!({"op": "sharing.resume", "confirmed": true})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(sharing_paused(&b_dir).unwrap(), None);
    let v = raw(json!({"op": "grant.issue", "peer": a_id, "spec": spec, "confirmed": true})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(h.grant_for(&a_id).unwrap().is_some());
    daemon.shutdown().await;
}

/// #387 PR E2 (K1): a resume the connector refuses (`not_confirmed`, as a
/// tool built before E2 sends it) leaves the pause in the store, so the
/// next start is paused too, and its message ("nothing was changed") is
/// true. With no connector running, only a resume with the yes clears the
/// pause; `resume_sharing` sends the yes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_resume_leaves_the_pause_in_place() {
    use batonly_connector::daemon::CommandState;
    use batonly_connector::daemon::activity::sharing_paused;
    use batonly_connector::daemon::control::{self, Submitted};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("resume-k1-b"), scratch("resume-k1-a"));
    let _ = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let p = control::pause_sharing(&b_dir, T, |_| {}).await.unwrap();
    assert!(matches!(p, Submitted::Done(_)), "{p:?}");
    let since = sharing_paused(&b_dir).unwrap();
    assert!(since.is_some());

    // Running: refused, and the pause stays.
    let out = control::resume_sharing_sending(&b_dir, &control::resume_body(), T, |_| {})
        .await
        .unwrap();
    let Submitted::Refused(e) = out else {
        panic!("not refused: {out:?}")
    };
    assert!(e.contains("nothing was changed"), "{e}");
    assert_eq!(sharing_paused(&b_dir).unwrap(), since, "the pause stays");

    // Stopped: the old body queues, and still changes nothing; the next
    // start is paused and refuses the queued command.
    daemon.shutdown().await;
    let out =
        control::resume_sharing_sending(&b_dir, &control::resume_body(), Duration::ZERO, |_| {})
            .await
            .unwrap();
    assert_eq!(out, Submitted::Queued(CommandState::NotRunning));
    assert_eq!(sharing_paused(&b_dir).unwrap(), since);
    let daemon = start_b(&b_dir, &fake).await;
    let act = batonly_connector::daemon::activity::activity(
        &b_dir,
        batonly_connector::daemon::activity::ActivityQuery::default(),
        Timestamp::now(),
    )
    .unwrap();
    assert_eq!(act.sharing_paused_since, since, "it started paused");
    daemon.shutdown().await;

    // Stopped, with the yes: the pause is cleared for the next start.
    let out = control::resume_sharing(&b_dir, Duration::ZERO, |_| {})
        .await
        .unwrap();
    assert_eq!(out, Submitted::Queued(CommandState::NotRunning));
    assert_eq!(sharing_paused(&b_dir).unwrap(), None);
    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(sharing_paused(&b_dir).unwrap(), None, "it starts unpaused");
    // Running, with the yes: the connector clears it.
    let p = control::pause_sharing(&b_dir, T, |_| {}).await.unwrap();
    assert!(matches!(p, Submitted::Done(_)), "{p:?}");
    let out = control::resume_sharing(&b_dir, T, |_| {}).await.unwrap();
    assert_eq!(out, Submitted::Done(control::Resumed { was_paused: true }));
    assert_eq!(sharing_paused(&b_dir).unwrap(), None);
    daemon.shutdown().await;
}

// ---------- unpairing and device key rotation ----------

/// A's device key and B's encryption key as A pinned it.
fn a_keys(a_dir: &Path, b: &DeviceId) -> (batonly_core::crypto::DeviceKey, [u8; 32]) {
    let a_dd = DataDir::new(a_dir);
    let (ident, _) = a_dd.identity(Timestamp::now()).unwrap();
    let rec = a_dd.load_peer(b).unwrap().unwrap().record;
    (
        batonly_core::crypto::DeviceKey::from_seed(&ident.device.seed()),
        rec.enc_pk(),
    )
}

/// An envelope of `kind`/`body` from `sender` to B.
fn seal_to(
    sender: &batonly_core::crypto::DeviceKey,
    b: &DeviceId,
    b_enc: &[u8; 32],
    seq: u64,
    kind: &str,
    body: Value,
) -> Value {
    use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
    let now = Timestamp::now();
    let Value::Object(body) = body else {
        panic!("body is an object")
    };
    seal_payload(
        &SealParams {
            sender,
            to: b,
            recipient_enc_pk: b_enc,
            id: new_envelope_id(now).unwrap(),
            ts: u64::try_from(now.unix_millis()).unwrap(),
            ttl: 3600,
        },
        &Payload::new(seq, kind, body),
    )
    .unwrap()
    .to_value()
}

/// Wait until `cond` holds on B's side, or panic after the timeout.
async fn until_b(what: &str, cond: impl FnMut() -> bool) {
    poll_until(what, Duration::from_millis(50), cond).await;
}

/// Clears the flag when dropped, panics included.
struct StopOnDrop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

fn revoked(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> bool {
    h.grant_for(peer)
        .unwrap()
        .is_some_and(|g| g.status == GrantStatus::Revoked)
}

fn canceled_reasons(h: &batonly_connector::daemon::DaemonHandle) -> Vec<String> {
    h.orchestrator()
        .store()
        .tasks_in_states(&[batonly_core::a2a::TaskState::Canceled])
        .unwrap()
        .iter()
        .filter_map(|t| {
            t.meta
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

fn rejected_reasons(h: &batonly_connector::daemon::DaemonHandle) -> Vec<String> {
    h.orchestrator()
        .store()
        .tasks_in_states(&[batonly_core::a2a::TaskState::Rejected])
        .unwrap()
        .iter()
        .filter_map(|t| {
            t.meta
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// An `a2a.request` body for a new Mode 1 task under some grant.
fn unverified_task_request() -> serde_json::Map<String, Value> {
    let id = || {
        batonly_core::envelope::new_envelope_id(Timestamp::now())
            .unwrap()
            .as_str()
            .to_owned()
    };
    let Value::Object(m) = json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {"jsonrpc": "2.0", "id": id(), "method": "SendMessage",
                "params": {"message": {"messageId": id(), "contextId": id(), "role": "ROLE_USER",
                                       "parts": [{"text": "hello"}]}}},
        "task": {"grant_id": id(), "grant_revision": 1, "agent_id": "research", "mode": 1}
    }) else {
        unreachable!()
    };
    m
}

/// The revocation reasons in a grant's audit log.
fn audited_revocations(
    h: &batonly_connector::daemon::DaemonHandle,
    b_dir: &Path,
    grant: &batonly_core::grant::Grant,
) -> Vec<String> {
    use batonly_connector::audit::{self, AuditEvent};
    h.orchestrator().release_audit_log(&grant.grant_id);
    let log = audit::log_path(&b_dir.join("connector").join("audit"), &grant.grant_id);
    audit::verify(&log, &grant.grant_id, None)
        .unwrap()
        .into_iter()
        .filter_map(|r| match r.event {
            AuditEvent::Revocation { reason, .. } => Some(reason),
            _ => None,
        })
        .collect()
}

/// A's `pair.remove` revokes A's grant like `batonly grant revoke` (its
/// running task ends `CANCELED` with `peer_unpaired`, the runtime cancels
/// it and drops A's token, the audit log has it), erases A's cards (C16),
/// deletes A's pin, takes A
/// off the relay allowlist, and nothing more is accepted from A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pair_remove_unpairs_and_cancels_a_running_task() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("unpair-b"), scratch("unpair-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let grant = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "Take your time");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    // Peer-file reloads keep running alongside (the tick and unknown
    // senders do them): none may bring A back once it is forgotten.
    // A blocking task: the runtime's drop waits for it without limit, so a
    // failed wait below must still stop it (the guard does, as the panic
    // unwinds), and it never outlives the timeout on its own either.
    // Without both, a failure here could spin this loop for hours.
    let reloading = StopOnDrop(Arc::new(std::sync::atomic::AtomicBool::new(true)));
    let reloader = {
        let (h, on) = (h.clone(), Arc::clone(&reloading.0));
        // Longer than the waits it overlaps (two `until_b`s and a sleep).
        let deadline = std::time::Instant::now() + 3 * T;
        tokio::task::spawn_blocking(move || {
            while on.load(std::sync::atomic::Ordering::SeqCst)
                && std::time::Instant::now() < deadline
            {
                h.reload_peers();
            }
        })
    };
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    a.client.push(&remove, None).await.unwrap();
    until_b("the grant revoked", || revoked(&h, &a_id)).await;
    until_b("A forgotten", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(reloading);
    reloader.await.unwrap();
    // Ended `CANCELED`, then erased with the rest of A's words (C16,
    // #1417): the audit log keeps the revocation.
    until_b("the task canceled and erased", || {
        h.orchestrator()
            .store()
            .tasks_in_states(&batonly_core::a2a::TaskState::ALL)
            .unwrap()
            .is_empty()
    })
    .await;
    assert_eq!(
        fake.cancel_calls().len(),
        1,
        "the runtime was told to cancel"
    );
    assert!(fake.dropped_peers().contains(&a_id), "A's token dropped");
    assert_eq!(audited_revocations(&h, &b_dir, &grant), ["peer_unpaired"]);
    until_b("A off the relay allowlist", || {
        h.wire().meta_prefixed("relay_remove/").unwrap().is_empty()
    })
    .await;

    // Nothing more from A is accepted: not a ping, not the remove again.
    let ping = seal_to(&a_key, &b, &b_enc, 10_001, "peer.ping", json!({}));
    assert_eq!(
        h.receive_envelope(&ping),
        ReceiveOutcome::Dropped(ErrorCode::UnknownSender)
    );
    assert_eq!(
        h.receive_envelope(&remove),
        ReceiveOutcome::Dropped(ErrorCode::UnknownSender)
    );
    // B cannot grant A again without pairing again.
    assert!(h.issue_tied(&a_id, &auto_spec()).await.is_err());
    daemon.shutdown().await;
}

/// Two `pair.remove`s committed before the connector acts on them (it
/// died in between): after the restart both are acted on, the second as a
/// no-op, and the grant is revoked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpairing_is_idempotent_across_a_restart() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("unpair2-b"), scratch("unpair2-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let grant = daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    daemon.shutdown().await;

    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let h = daemon.handle();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    for seq in [10_000, 10_001] {
        let env = seal_to(&a_key, &b, &b_enc, seq, "pair.remove", json!({}));
        assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    }
    assert_eq!(h.wire().pending_inbox().unwrap().len(), 2);
    drop(h);
    daemon.kill().await;

    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    until_b("both acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert!(revoked(&h, &a_id));
    assert!(DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none());
    assert_eq!(audited_revocations(&h, &b_dir, &grant), ["peer_unpaired"]);
    daemon.shutdown().await;
}

/// A `pair.remove` from a device that is not paired, or claiming to be A
/// but not signed by A's key, changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_pair_remove_is_ignored() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("forged-b"), scratch("forged-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (_, b_enc) = a_keys(&a_dir, &b);

    let stranger = batonly_core::crypto::DeviceKey::generate().unwrap();
    let env = seal_to(&stranger, &b, &b_enc, 1, "pair.remove", json!({}));
    assert_eq!(
        h.receive_envelope(&env),
        ReceiveOutcome::Dropped(ErrorCode::UnknownSender)
    );
    // The same, relabelled as A's: its signature is not A's.
    let mut forged = env.clone();
    forged["h"]["from"] = json!(a_id);
    assert!(matches!(
        h.receive_envelope(&forged),
        ReceiveOutcome::Dropped(_)
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!revoked(&h, &a_id));
    assert!(DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_some());
    daemon.shutdown().await;
}

/// A rotates its device key (pairing.md § Key rotation): a rotation that
/// does not verify, or is dated ahead, is refused; a valid one revokes the
/// old key's grant (`peer_key_rotated`), forgets the old key and pins the
/// new one unverified and allowlisted, so the two can re-verify. Until B's
/// user re-verifies it, its tasks are refused (`peer_unverified`) and B
/// cannot grant it; `peer.confirm` starts a re-verification (nothing is
/// trusted from a code computed from the keys), the new key's user accepts,
/// both see the same fresh words, and B's *Match* re-issues the grant. A
/// later rotation of the new key must be newer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_rotation_waits_for_the_safety_code_re_check() {
    use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
    use batonly_core::pairing::Rotation;
    watchdog();

    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rotate-b"), scratch("rotate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let spec = GrantSpec {
        concurrent_tasks: 3,
        ..auto_spec()
    };
    let old_grant = h.issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "Take your time");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let old_code = DataDir::new(&b_dir)
        .load_peer(&a_id)
        .unwrap()
        .unwrap()
        .record
        .safety_code;
    let new_key = DeviceKey::generate().unwrap();
    let new_id = new_key.device_id();
    let enc = EncryptionSecret::generate().unwrap();
    let st = EncKeyStatement::sign(&new_key, &enc.public_key(), Timestamp::now());
    let at = Timestamp::now();
    let update = |rotate: Value, seq: u64| {
        seal_to(
            &a_key,
            &b,
            &b_enc,
            seq,
            "identity.update",
            json!({ "rotate": rotate }),
        )
    };

    // Refused: sig_new is not the new key's; dated an hour ahead.
    let mut bad = Rotation::sign(&a_key, &new_key, &st, at).unwrap();
    bad["sig_new"] = bad["sig_old"].clone();
    let ahead = Rotation::sign(&a_key, &new_key, &st, at.plus_seconds(3600)).unwrap();
    for (seq, r) in [(10_000, bad), (10_001, ahead)] {
        assert_eq!(
            h.receive_envelope(&update(r, seq)),
            ReceiveOutcome::Accepted
        );
    }
    until_b("both acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert!(!revoked(&h, &a_id));
    assert!(DataDir::new(&b_dir).load_peer(&new_id).unwrap().is_none());

    // The valid rotation.
    let good = Rotation::sign(&a_key, &new_key, &st, at).unwrap();
    a.client.push(&update(good, 10_002), None).await.unwrap();
    until_b("the old grant revoked", || revoked(&h, &a_id)).await;
    until_b("the old key forgotten", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    until_b("the task canceled", || {
        canceled_reasons(&h) == ["peer_key_rotated"]
    })
    .await;
    assert_eq!(
        audited_revocations(&h, &b_dir, &old_grant),
        ["peer_key_rotated"]
    );
    let pinned = DataDir::new(&b_dir).load_peer(&new_id).unwrap().unwrap();
    assert!(
        !pinned.record.safety_code_verified,
        "waits for the re-check"
    );
    // Nothing is computed from the new key: the words last compared stay.
    assert_eq!(pinned.record.safety_code, old_code);
    assert_eq!(pinned.record.enc_key, st);

    // The new key is a peer now (it can re-verify), allowlisted on the
    // relay, but unverified: its task is refused at admission and B cannot
    // grant it.
    assert!(
        DataDir::new(&b_dir)
            .load_peer(&new_id)
            .unwrap()
            .is_some_and(|p| !p.record.safety_code_verified)
    );
    let submitted = fake.submissions().len();
    let mut new_side = {
        let ident = batonly_core::crypto::DeviceIdentity {
            device: DeviceKey::from_seed(&new_key.seed()),
            enc_keys: batonly_core::crypto::EncKeyRing::with_current(
                &new_key,
                EncryptionSecret::from_bytes(*enc.to_bytes()),
                Timestamp::now(),
            ),
        };
        common::OtherSide::new(ident, &b_dir, 0)
    };
    // The new key's probe (pairing.md § Key rotation; #764): the statement
    // the rotation carried, again, from the new ID. It is the one B pinned,
    // so nothing changes. A statement that is not newer and not that one
    // (the same time, another key) is refused, and nothing changes either.
    let pin = || DataDir::new(&b_dir).load_peer(&new_id).unwrap().unwrap();
    let pin_before = pin();
    let other = EncryptionSecret::generate().unwrap();
    let not_newer = EncKeyStatement::sign(&new_key, &other.public_key(), st.created_at);
    for statement in [st.to_value(), not_newer.to_value()] {
        let Value::Object(body) = json!({ "enc_key": statement }) else {
            unreachable!()
        };
        let probe = new_side.seal("identity.update", body);
        assert_eq!(h.receive_envelope(&probe), ReceiveOutcome::Accepted);
        until_b("the update acted on", || {
            h.wire().pending_inbox().unwrap().is_empty()
        })
        .await;
        assert_eq!(pin(), pin_before);
    }
    let request = new_side.seal("a2a.request", unverified_task_request());
    assert_eq!(h.receive_envelope(&request), ReceiveOutcome::Accepted);
    until_b("the task refused", || {
        rejected_reasons(&h).contains(&"peer_unverified".to_owned())
    })
    .await;
    let refused = h
        .issue_tied(&new_id, &auto_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("unverified"), "{refused}");
    assert_eq!(fake.submissions().len(), submitted);
    assert!(h.grant_for(&new_id).unwrap().is_none());

    // The new key's device allows B on the relay (it registered and
    // allowlisted B before sending the rotation).
    let (mut nc, _) = Client::connect(
        &relay.url(),
        new_key.signing_key(),
        &ClientOptions::default(),
    )
    .await
    .unwrap();
    nc.peers_allow(&b).await.unwrap();

    // B's user runs `batonly pair confirm`: a re-verification starts, and
    // nothing is trusted yet.
    let out = submit_command(&b_dir, &json!({"op": "peer.confirm", "peer": new_id}), T)
        .await
        .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["view"]["stage"]["stage"], "waiting_for_peer", "{v}");
    let session: Uuid7 = v["view"]["session"].as_str().unwrap().parse().unwrap();
    assert!(h.grant_for(&new_id).unwrap().is_none());
    // The new key's user is asked, and accepts.
    let mut prompted = false;
    poll_until("the request", Duration::from_millis(50), || {
        prompted |= new_side.read(&h).iter().any(|s| {
            s.notices
                .iter()
                .any(|n| matches!(n, batonly_core::pairing::reverify::Notice::Prompt { .. }))
        });
        prompted
    })
    .await;
    let step = new_side
        .engine
        .accept_prompt(&session, Timestamp::now())
        .unwrap();
    new_side.send(&h, &step);
    // B reveals once the relay took it; both show the same words.
    let mut words = None;
    poll_until("the reveal", Duration::from_millis(50), || {
        for s in new_side.read(&h) {
            for n in s.notices {
                if let batonly_core::pairing::reverify::Notice::Words { code, .. } = n {
                    words = Some(code.words().map(str::to_owned).to_vec());
                }
            }
        }
        words.is_some()
    })
    .await;
    let words = words.unwrap();
    until_b("B shows the words", || {
        h.reverify_view(&new_id)
            .is_some_and(|v| matches!(v.stage, Stage::Compare { .. }))
    })
    .await;
    let Stage::Compare { words: b_words, .. } = h.reverify_view(&new_id).unwrap().stage else {
        unreachable!()
    };
    assert_eq!(b_words, words, "both screens show the same words");
    // Other words than those shown are refused.
    let mut wrong = words.clone();
    wrong.reverse();
    assert!(
        h.reverify_decide(&new_id, &session, true, &wrong)
            .await
            .is_err()
    );
    assert!(h.grant_for(&new_id).unwrap().is_none());

    // B's user taps Match: the grant is re-issued.
    let (view, reissued) = h
        .reverify_decide(&new_id, &session, true, &words)
        .await
        .unwrap();
    assert!(matches!(view.stage, Stage::Done { ref outcome, .. } if outcome == "match"));
    let reissued = reissued.unwrap().expect("the grant is re-issued");
    assert_eq!(h.grant_for(&new_id).unwrap().unwrap(), reissued);
    assert_eq!(reissued.status, GrantStatus::Active);
    assert_eq!(reissued.requester, new_id);
    assert_ne!(reissued.grant_id, old_grant.grant_id);
    assert_eq!(reissued.concurrent_tasks, 3, "the old grant's policy");
    assert_eq!(reissued.agents, old_grant.agents);
    assert!(fake.provisioned_peers().contains(&new_id));
    let pin = DataDir::new(&b_dir).load_peer(&new_id).unwrap().unwrap();
    assert!(pin.record.safety_code_verified);
    assert_eq!(pin.record.safety_code_version, 2);
    assert_eq!(pin.record.safety_code.to_string(), words.join(" "));
    assert!(h.wire().meta_prefixed("rotation/").unwrap().is_empty());

    // A routine re-check of that key later is no rotation's: its Match
    // reports no grant re-issued, and the key keeps the one it holds.
    let ended = new_side
        .engine
        .decide(&session, true, Timestamp::now())
        .unwrap();
    new_side.send(&h, &ended);
    let again: Uuid7 = h.reverify_start(&new_id).unwrap().session.parse().unwrap();
    let mut prompted = false;
    poll_until("the second request", Duration::from_millis(50), || {
        prompted |= new_side.read(&h).iter().any(|s| {
            s.notices.iter().any(|n| {
                matches!(n, batonly_core::pairing::reverify::Notice::Prompt { session, .. } if *session == again)
            })
        });
        prompted
    })
    .await;
    let step = new_side
        .engine
        .accept_prompt(&again, Timestamp::now())
        .unwrap();
    new_side.send(&h, &step);
    until_b("B shows the words again", || {
        h.reverify_view(&new_id).is_some_and(|v| {
            v.session == again.as_str() && matches!(v.stage, Stage::Compare { .. })
        })
    })
    .await;
    let Stage::Compare { words: shown, .. } = h.reverify_view(&new_id).unwrap().stage else {
        unreachable!()
    };
    let (view, grant) = h
        .reverify_decide(&new_id, &again, true, &shown)
        .await
        .unwrap();
    assert!(matches!(view.stage, Stage::Done { ref outcome, .. } if outcome == "match"));
    assert!(grant.unwrap().is_none(), "no rotation waited for it");
    assert_eq!(h.grant_for(&new_id).unwrap().unwrap(), reissued);
    nc.close().await;
    // Confirming again is refused.
    assert!(h.confirm_peer(&new_id).is_err());

    // A rotation of the new key dated no later than the one that pinned it
    // is refused.
    let newer = DeviceKey::generate().unwrap();
    let st2 = EncKeyStatement::sign(&newer, &enc.public_key(), Timestamp::now());
    let stale = Rotation::sign(&new_key, &newer, &st2, at).unwrap();
    let env = seal_to(
        &new_key,
        &b,
        &b_enc,
        new_side.seq + 1,
        "identity.update",
        json!({ "rotate": stale }),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b("acted on", || h.wire().pending_inbox().unwrap().is_empty()).await;
    assert!(!revoked(&h, &new_id));
    assert!(
        DataDir::new(&b_dir)
            .load_peer(&newer.device_id())
            .unwrap()
            .is_none()
    );
    daemon.shutdown().await;
}

// ---------- A's encryption key rotation ----------

/// As if A and B had paired 31 days ago: A's encryption key (the same
/// secret) is dated then, in A's ring and in B's pin, and so is A's pin of
/// B. Returns the statement B pinned. B's connector must not be running.
fn paired_31_days_ago(
    a_dir: &Path,
    b_dir: &Path,
    a: &DeviceId,
    b: &DeviceId,
) -> batonly_core::crypto::EncKeyStatement {
    use batonly_core::crypto::{DeviceIdentity, EncKeyRing, EncryptionSecret};
    let then = Timestamp::now().plus_seconds(-31 * 86_400);
    let a_dd = DataDir::new(a_dir);
    let store = a_dd.key_store().unwrap();
    let (mut id, _) = DeviceIdentity::load_or_create(&store, Timestamp::now()).unwrap();
    let secret = EncryptionSecret::from_bytes(*id.enc_keys.current().secret.to_bytes());
    id.enc_keys = EncKeyRing::with_current(&id.device, secret, then);
    id.save(&store).unwrap();
    let st = id.enc_keys.current_statement().clone();
    let b_dd = DataDir::new(b_dir);
    let mut pin = b_dd.load_peer(a).unwrap().unwrap();
    pin.record.enc_key = st.clone();
    pin.record.paired_at = then;
    b_dd.save_peer(&pin).unwrap();
    let mut pin = a_dd.load_peer(b).unwrap().unwrap();
    pin.record.paired_at = then;
    a_dd.save_peer(&pin).unwrap();
    st
}

/// A's current encryption key statement, as its key store holds it.
fn a_current_key(a_dir: &Path) -> batonly_core::crypto::EncKeyStatement {
    let store = DataDir::new(a_dir).key_store().unwrap();
    let (id, _) =
        batonly_core::crypto::DeviceIdentity::load_or_create(&store, Timestamp::now()).unwrap();
    id.enc_keys.current_statement().clone()
}

/// The key ID of A's key that B has pinned.
fn pinned_by_b(b_dir: &Path, a: &DeviceId) -> String {
    DataDir::new(b_dir)
        .load_peer(a)
        .unwrap()
        .unwrap()
        .record
        .enc_key
        .kid
        .as_str()
        .to_owned()
}

/// A's key ring as it is past the retired key's retention (14 days after
/// the rotation, and an hour): the retired secret is deleted.
fn a_retires_the_old_key(a_dir: &Path) {
    use batonly_core::crypto::{DeviceIdentity, ENC_KEY_RETENTION_SECS};
    let store = DataDir::new(a_dir).key_store().unwrap();
    let (mut id, _) = DeviceIdentity::load_or_create(&store, Timestamp::now()).unwrap();
    assert_eq!(id.enc_keys.retired().len(), 1);
    let later = Timestamp::now().plus_seconds(ENC_KEY_RETENTION_SECS + 3600);
    let done = id.maintain_and_save(&store, later).unwrap();
    assert!(done.rotated.is_none());
    assert!(id.enc_keys.retired().is_empty());
}

/// A's encryption key is due for rotation (pairing.md § Key rotation): A
/// rotates as it starts and sends the new key to B, which pins it. B's
/// results are then sealed to the new key and open on A, also once A has
/// deleted the old secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotated_encryption_key_reaches_b_and_bs_results_open_after_the_old_key_is_gone() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("enc-rotate-b"), scratch("enc-rotate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let old = paired_31_days_ago(&a_dir, &b_dir, &a_id, &b);
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Before."));
    fake.script(Behaviour::complete_text("After."));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;

    // A starts: the key rotates, and the new key is queued for B.
    let mut a = A::open(&a_dir).await;
    let new = a_current_key(&a_dir);
    assert_ne!(new.kid, old.kid);
    let queued = a.req.store().outbox_pending().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].peer, b.as_str());
    // A's record of what it sent B (key ID and time): unchanged at the end
    // means it was sent once.
    let sent_key = format!("requester/enc_key_sent/{b}");
    let sent = a.req.store().meta(&sent_key).unwrap().unwrap();
    assert!(sent.contains(new.kid.as_str()), "{sent}");
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    until_b("B pins A's new key", || {
        pinned_by_b(&b_dir, &a_id) == new.kid.as_str()
    })
    .await;

    // B's result is sealed to the new key.
    let local = send(&mut a, &b, "Before the old key is gone.");
    a.until("COMPLETED", |r| completed(r, &local)).await;

    // Past the old key's retention: A holds only the new key, and B's
    // result still opens.
    drop(a);
    a_retires_the_old_key(&a_dir);
    let mut a = A::open(&a_dir).await;
    let local = send(&mut a, &b, "After the old key is gone.");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.artifacts[0].text.as_deref(), Some("After."));
    // The key was sent once, and B still holds it.
    assert_eq!(a.req.store().meta(&sent_key).unwrap().unwrap(), sent);
    assert_eq!(pinned_by_b(&b_dir, &a_id), new.kid.as_str());
    assert_eq!(a_current_key(&a_dir).kid, new.kid);
    daemon.shutdown().await;
}

/// B is offline when A's key rotates: the `identity.update` waits in A's
/// outbox (across a restart, queued once), then in B's mailbox at the
/// relay, and B pins the new key when it comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotated_encryption_key_reaches_b_when_it_comes_back_online() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("enc-offline-b"), scratch("enc-offline-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Done."));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    drop(a);
    daemon.shutdown().await;

    // B is offline; a month on, A's key is due.
    let old = paired_31_days_ago(&a_dir, &b_dir, &a_id, &b);
    let a = Requester::open(&a_dir).unwrap();
    assert_eq!(a.store().outbox_pending().unwrap().len(), 1);
    // A stops before it could push; the next run pushes it, queued once.
    drop(a);
    let mut a = A::open(&a_dir).await;
    let new = a_current_key(&a_dir);
    assert_ne!(new.kid, old.kid);
    assert_eq!(a.req.store().outbox_pending().unwrap().len(), 1);
    a.req.flush(&mut a.client).await.unwrap();
    assert!(a.req.store().outbox_pending().unwrap().is_empty());
    assert_eq!(pinned_by_b(&b_dir, &a_id), old.kid.as_str());

    // B comes back: it pins the new key, and its result opens on A.
    let daemon = start_b(&b_dir, &fake).await;
    until_b("B pins A's new key", || {
        pinned_by_b(&b_dir, &a_id) == new.kid.as_str()
    })
    .await;
    let local = send(&mut a, &b, "Once B is back.");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    daemon.shutdown().await;
}

/// The key IDs of the envelopes of type `kind` B sealed for `a`, oldest
/// first.
fn sealed_to(h: &batonly_connector::daemon::DaemonHandle, a: &DeviceId, kind: &str) -> Vec<String> {
    h.wire()
        .sent_envelopes(a)
        .unwrap()
        .into_iter()
        .filter(|(k, _)| k == kind)
        .map(|(_, e)| e["h"]["rkid"].as_str().unwrap().to_owned())
        .collect()
}

/// #446: A's key rotated and its old secret is gone, but B still pins the
/// old key (A's announcement was lost). B's answer, sealed to the old key,
/// is refused (`envelope.stale_key`); B pins A's new key from the reply and
/// seals the answer again in a new envelope, and A gets it: A learns B's
/// task from that answer alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_answer_is_delivered_after_b_seals_it_again() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("stale-b"), scratch("stale-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Done."));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    drop(a);
    daemon.shutdown().await;

    // A month on, A's key rotates, and its announcement to B is lost.
    let old = paired_31_days_ago(&a_dir, &b_dir, &a_id, &b);
    let a = Requester::open(&a_dir).unwrap();
    for e in a.store().outbox_pending().unwrap() {
        a.store().outbox_done(&e.envelope_id).unwrap();
    }
    let new = a_current_key(&a_dir);
    assert_ne!(new.kid, old.kid);
    // Recorded as sent two hours ago: A's `stale_key` reply carries its key.
    let two_hours_ago = u64::try_from(Timestamp::now().unix_millis()).unwrap() - 7_200_000;
    a.store()
        .set_meta(
            &format!("requester/enc_key_sent/{b}"),
            &json!({"kid": new.kid.as_str(), "at_ms": two_hours_ago}).to_string(),
        )
        .unwrap();
    drop(a);
    // Past the old key's retention: A holds only the new key.
    a_retires_the_old_key(&a_dir);
    assert_eq!(pinned_by_b(&b_dir, &a_id), old.kid.as_str());

    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut a = A::open(&a_dir).await;
    let local = send(&mut a, &b, "Answered to the old key first.");
    // Pushed, and nothing read yet: B answers to the key it pins.
    a.req.flush(&mut a.client).await.unwrap();
    until_b("B answers to A's old key", || {
        sealed_to(&h, &a_id, "a2a.response") == [old.kid.as_str()]
    })
    .await;
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert_eq!(pinned_by_b(&b_dir, &a_id), new.kid.as_str());
    // The answer went again in a new envelope to the new key (anything
    // after it answers A's later requests).
    let answers = sealed_to(&h, &a_id, "a2a.response");
    assert_eq!(
        answers[..2],
        [old.kid.as_str(), new.kid.as_str()],
        "{answers:?}"
    );
    // Two envelopes, not one sealed twice: distinct IDs.
    let ids: Vec<String> = h
        .wire()
        .sent_envelopes(&a_id)
        .unwrap()
        .into_iter()
        .filter(|(k, _)| k == "a2a.response")
        .map(|(_, e)| e["h"]["id"].as_str().unwrap().to_owned())
        .collect();
    assert_ne!(ids[0], ids[1]);
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.artifacts[0].text.as_deref(), Some("Done."));
    daemon.shutdown().await;
}

/// #446: B's encryption key rotated outside the connector (`batonly pair`
/// loaded the identity first once the key was due). The connector tells A
/// the new key when it starts, exactly once, also across a restart, and A
/// pins it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_rotated_outside_the_connector_is_announced_once() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cli-rotate-b"), scratch("cli-rotate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Done."));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    drop(a);
    daemon.shutdown().await;
    let updates =
        |h: &batonly_connector::daemon::DaemonHandle| sealed_to(h, &a_id, "identity.update").len();

    // B and A paired a month ago, with B's key created then; another of
    // B's programs loads B's identity first, and the key rotates there.
    let old = paired_31_days_ago(&b_dir, &a_dir, &b, &a_id);
    let store = DataDir::new(&b_dir).key_store().unwrap();
    let (id, done) =
        batonly_core::crypto::DeviceIdentity::load_or_create(&store, Timestamp::now()).unwrap();
    let new = id.enc_keys.current_statement().clone();
    assert!(done.rotated.is_some());
    assert_ne!(new.kid, old.kid);

    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(updates(&daemon.handle()), 1);
    let mut a = A::open(&a_dir).await;
    a.until("A pins B's new key", |_| {
        pinned_by_b(&a_dir, &b) == new.kid.as_str()
    })
    .await;
    // Not again after a restart.
    daemon.shutdown().await;
    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(updates(&daemon.handle()), 1);
    // B's answer is sealed to A's key, and A's request to B's new one.
    let local = send(&mut a, &b, "After B's rotation.");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert_eq!(updates(&daemon.handle()), 1);
    daemon.shutdown().await;
}

/// #446: `batonly pair` pairs a new device while the connector runs, and
/// rotates B's due key as it loads it. The connector reads the key once the
/// new pairing is read (its next tick, not the hourly housekeeping) and
/// tells A, paired before, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_rotated_by_a_pairing_is_announced_when_the_pairing_is_read() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("import-rotate-b"), scratch("import-rotate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    drop(a);
    let h = daemon.handle();
    let updates =
        |h: &batonly_connector::daemon::DaemonHandle| sealed_to(h, &a_id, "identity.update").len();

    // A month on, with the connector running: B's key is due, and
    // `batonly pair` rotates it as it loads the identity.
    let old = paired_31_days_ago(&b_dir, &a_dir, &b, &a_id);
    let store = DataDir::new(&b_dir).key_store().unwrap();
    let (id, done) =
        batonly_core::crypto::DeviceIdentity::load_or_create(&store, Timestamp::now()).unwrap();
    assert!(done.rotated.is_some());
    let new = id.enc_keys.current_statement().clone();
    assert_ne!(new.kid, old.kid);
    // Ticks without a new pairing: nothing yet.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(updates(&h), 0);

    // The new pairing's file appears.
    let c = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
    let mut pin = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    pin.record.device_id = c.device.device_id();
    pin.record.enc_key = c.enc_keys.current_statement().clone();
    pin.record.paired_at = Timestamp::now();
    pin.record.name = Some("C".into());
    pin.last_seq_sent = 0;
    pin.last_seq_received = 0;
    pin.seen = Vec::new();
    DataDir::new(&b_dir).save_peer(&pin).unwrap();
    until_b("B tells A its new key", || updates(&h) == 1).await;
    let mut a = A::open(&a_dir).await;
    a.until("A pins B's new key", |_| {
        pinned_by_b(&a_dir, &b) == new.kid.as_str()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(updates(&h), 1, "once");
    daemon.shutdown().await;
}

/// #139, end to end: A resubmits an interrupted task while the grant's only
/// slot is taken; B rejects the attempt and does not link the old task, and
/// A no longer marks the old task resubmitted, so its views offer it again.
/// Once the slot frees, A resubmits it again, B takes it, and the old task
/// is marked resubmitted for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_resubmission_can_be_sent_again_once_a_slot_frees() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rejected139-b"), scratch("rejected139-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    fake.set_restart_behaviour(RestartBehaviour::Vanish);
    let daemon = start_b(&b_dir, &fake).await;
    let g = GrantSpec {
        concurrent_tasks: 1,
        ..auto_spec()
    };
    daemon.handle().issue_tied(&a_id, &g).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    daemon.kill().await;
    fake.restart(0);
    let daemon = start_b(&b_dir, &fake).await;
    a.until("FAILED, resubmittable", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Failed) && t.resubmittable == Some(true))
    })
    .await;

    // Another task takes the only slot; the resubmission is rejected.
    fake.script(Behaviour::Block);
    let blocker = send(&mut a, &b, "blocker");
    a.until("blocker WORKING", |r| {
        r.store()
            .task(&blocker)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    let r1 = a
        .req
        .resubmit_task_minting(&local, Vec::new())
        .await
        .unwrap();
    assert!(r1.old.resubmitted, "marked while the attempt is out");
    let r1_id = r1.task.local_id.clone();
    a.until("the attempt REJECTED", |r| {
        r.store()
            .task(&r1_id)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Rejected))
    })
    .await;
    let r1v = a.req.store().task(&r1_id).unwrap().unwrap();
    assert!(r1v.task_id.is_some(), "B named the rejected attempt");
    assert_eq!(r1v.resubmit_of.as_deref(), Some(local.as_str()));
    let old = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(old.state, Some(TaskState::Failed));
    assert_eq!(old.resubmittable, Some(true));
    assert!(
        !old.resubmitted,
        "every newer attempt was rejected: offered again"
    );
    a.req.resubmit_check(&local).unwrap();

    // The slot frees: the second resubmission is taken and links the old task.
    fake.release_blocked(&Behaviour::complete_text("blocker done"));
    a.until("blocker done", |r| completed(r, &blocker)).await;
    fake.script(Behaviour::complete_text("second try"));
    let r2 = a
        .req
        .resubmit_task_minting(&local, Vec::new())
        .await
        .unwrap();
    let r2_id = r2.task.local_id.clone();
    a.until("the second attempt done", |r| completed(r, &r2_id))
        .await;
    let old = a.req.store().task(&local).unwrap().unwrap();
    assert!(old.resubmitted);
    assert!(
        a.req.resubmit_check(&local).is_err(),
        "resubmitted for good"
    );
    daemon.shutdown().await;
}

/// A TCP proxy to `upstream`. Connections numbered up to `frozen` (the
/// first is 1) stop passing bytes either way but stay open: a half-open
/// connection, as after sleep or a network change. `accepted` counts the
/// connections made.
async fn freezing_proxy(
    upstream: std::net::SocketAddr,
    frozen: Arc<std::sync::atomic::AtomicU64>,
    accepted: Arc<std::sync::atomic::AtomicU64>,
) -> std::net::SocketAddr {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut number = 0u64;
        loop {
            let Ok((down, _)) = listener.accept().await else {
                return;
            };
            number += 1;
            accepted.store(number, Ordering::SeqCst);
            let Ok(up) = tokio::net::TcpStream::connect(upstream).await else {
                continue;
            };
            let (dr, dw) = down.into_split();
            let (ur, uw) = up.into_split();
            let pairs: [(
                Box<dyn AsyncRead + Unpin + Send>,
                Box<dyn AsyncWrite + Unpin + Send>,
            ); 2] = [(Box::new(dr), Box::new(uw)), (Box::new(ur), Box::new(dw))];
            for (mut r, mut w) in pairs {
                let frozen = Arc::clone(&frozen);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    loop {
                        let n = match r.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        // Frozen: swallow the bytes, keep the socket open.
                        if frozen.load(Ordering::SeqCst) >= number {
                            continue;
                        }
                        if w.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    addr
}

/// #181: a relay connection that goes silent (no pong, no close, no RST)
/// is given up after `silent_for`, without waiting for TCP, and the
/// connector connects again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_relay_connection_is_dropped_and_replaced() {
    watchdog();
    let relay = Relay::start().await;
    let frozen = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let accepted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let proxy = freezing_proxy(
        relay.running.local_addr(),
        Arc::clone(&frozen),
        Arc::clone(&accepted),
    )
    .await;
    let b_dir = scratch("silent-b");
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.relay_url = Some(format!("ws://127.0.0.1:{}/v1/ws", proxy.port()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.relay_timing = RelayTiming {
        ping: Duration::from_millis(200),
        silent_for: Duration::from_millis(1_000),
        request: Duration::from_millis(1_000),
    };
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    // Pongs keep a live connection up well past `silent_for`: still the
    // first connection, never dropped and replaced in between.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a live connection was dropped"
    );
    // Freeze the first connection: no close, no RST, nothing.
    frozen.store(1, std::sync::atomic::Ordering::SeqCst);
    let t0 = tokio::time::Instant::now();
    assert!(
        daemon.wait_disconnected(T).await,
        "the silent connection was not dropped"
    );
    // Long before TCP would give up.
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    // A fresh connection (not frozen) comes up.
    assert!(daemon.wait_connected(T).await, "no reconnect");
    daemon.shutdown().await;
}

/// #489: a relay that lost its allowlist (B's paired A is no longer on it)
/// gets A back when the connector connects; nobody else is added.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connector_allows_a_paired_device_again_when_the_relay_lost_it() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lost-allow-b"), scratch("lost-allow-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    // The relay forgets B's allowlist.
    let (id, _) = DataDir::new(&b_dir).identity(Timestamp::now()).unwrap();
    let (mut c, _) = Client::connect(
        &relay.url(),
        id.device.signing_key(),
        &ClientOptions::default(),
    )
    .await
    .unwrap();
    c.peers_remove(&a_id).await.unwrap();
    assert!(c.peers_list().await.unwrap().is_empty());
    c.close().await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon.shutdown().await;
    let _ = b;
    let (mut c, _) = Client::connect(
        &relay.url(),
        id.device.signing_key(),
        &ClientOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(c.peers_list().await.unwrap(), vec![a_id.to_string()]);
}

/// #489: a pin not verified is not allowed again when the relay lost the
/// allowlist.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connector_does_not_allow_an_unverified_pin_again() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lost-allow-unv-b"), scratch("lost-allow-unv-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let dd = DataDir::new(&b_dir);
    let mut pin = dd.load_peer(&a_id).unwrap().unwrap();
    pin.record.safety_code_verified = false;
    dd.save_peer(&pin).unwrap();
    let (id, _) = dd.identity(Timestamp::now()).unwrap();
    let url = relay.url();
    let (mut c, _) = Client::connect(&url, id.device.signing_key(), &ClientOptions::default())
        .await
        .unwrap();
    c.peers_remove(&a_id).await.unwrap();
    c.close().await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon.shutdown().await;
    let (mut c, _) = Client::connect(&url, id.device.signing_key(), &ClientOptions::default())
        .await
        .unwrap();
    assert!(c.peers_list().await.unwrap().is_empty());
}

/// #230: under a grant with no wall-clock cap, B's connector holds the task
/// to its own ceiling and says so in the task's `caps` metadata. A adopts
/// it as the wall clock that holds (and when it ends) without making it
/// A's own request, and the task ends `cap_wall_clock` at that time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sees_bs_wall_clock_ceiling_under_a_grant_without_one() {
    const CEILING_S: u64 = 3;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("ceiling-b"), scratch("ceiling-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let mut opts = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    opts.tick = Duration::from_millis(100);
    opts.orchestrator.ready_poll = Duration::from_millis(10);
    opts.orchestrator.default_wall_clock_s = Some(CEILING_S);
    let daemon = Daemon::start(opts).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");

    let spec = GrantSpec {
        wall_clock_s: None,
        no_wall_clock: true,
        expect_new: true,
        ..auto_spec()
    };
    let out = submit_command(
        &b_dir,
        &json!({"op": "grant.issue", "peer": a_id, "spec": spec}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(done) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(done["ok"], true, "{done}");
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;
    let grant = a.req.grant(&b).unwrap().unwrap();
    assert!(
        grant.agents[0].max_caps(&grant.caps).wall_clock_s.is_none(),
        "the grant sets no wall-clock cap"
    );

    // A asks for no wall-clock cap either.
    let local = send(&mut a, &b, "Take your time.");
    let sent = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(
        sent.effective_caps().wall_clock_s,
        None,
        "unknown before B answers"
    );
    a.until("B's wall-clock caps and start", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| saw_bs_wall_clock(&t))
    })
    .await;
    let t = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(t.effective_caps().wall_clock_s, Some(CEILING_S));
    assert_eq!(t.caps.wall_clock_s, None, "A's own request stays as sent");
    let start: Timestamp = t.wall_clock_started_at.as_deref().unwrap().parse().unwrap();
    let end: Timestamp = t.wall_clock_ends_at().unwrap().parse().unwrap();
    assert_eq!(
        end.unix_millis() - start.unix_millis(),
        i64::try_from(CEILING_S * 1000).unwrap()
    );
    assert!(
        (Timestamp::now().unix_millis() - start.unix_millis()).abs() < 60_000,
        "started about now"
    );

    // B's connector stops it there.
    a.until("FAILED cap_wall_clock", |r| {
        r.store().task(&local).unwrap().is_some_and(|t| {
            t.state == Some(TaskState::Failed) && t.reason.as_deref() == Some("cap_wall_clock")
        })
    })
    .await;
    let t = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(t.effective_caps().wall_clock_s, Some(CEILING_S));
    daemon.shutdown().await;
}

/// A relay whose connections end 0.1 s after their last traffic (an idle
/// timeout far shorter than the daemon's ping), with `auth_per_hour`
/// successful auths per device, behind a proxy that counts connections;
/// and a daemon that uses it.
async fn short_lived_relay(
    name: &str,
    auth_per_hour: u32,
) -> (
    common::Scratch,
    batonly_relay::Running,
    Arc<std::sync::atomic::AtomicU64>,
    Daemon,
) {
    let mut c = batonly_relay::config::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        relay_id: "127.0.0.1".to_owned(),
        ..batonly_relay::config::Config::default()
    };
    c.timeouts.sweep_ms = 3_600_000;
    c.timeouts.shutdown_grace_ms = 2_000;
    c.timeouts.idle_ms = 100;
    c.limits.auth_per_hour = auth_per_hour;
    let running = batonly_relay::start(
        c,
        Arc::new(MemoryMailbox::new()),
        Arc::new(batonly_relay_client::clock::SystemClock),
    )
    .await
    .unwrap();
    let never = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let accepted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let proxy = freezing_proxy(running.local_addr(), never, Arc::clone(&accepted)).await;
    let b_dir = scratch(name);
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.relay_url = Some(format!("ws://127.0.0.1:{}/v1/ws", proxy.port()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    (b_dir, running, accepted, daemon)
}

/// Wait until the proxy has accepted `n` connections; when that happened.
async fn accepted_at_least(
    accepted: &std::sync::atomic::AtomicU64,
    n: u64,
) -> tokio::time::Instant {
    poll_until(
        &format!("{n} connections at the proxy"),
        Duration::from_millis(5),
        || accepted.load(std::sync::atomic::Ordering::SeqCst) >= n,
    )
    .await
}

/// #245: a relay that accepts the connection and then closes it soon after
/// gets reconnects with growing waits, not one every 250 ms. The backoff
/// used to start over on every successful connect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_the_relay_closes_at_once_back_off() {
    watchdog();
    let (_dir, _relay, accepted, daemon) = short_lived_relay("backoff-b", 300).await;
    // Counted from the first connection the proxy saw, not from the
    // daemon's "connected" state, which lasts only 0.1 s here.
    let first = accepted_at_least(&accepted, 1).await;
    let at_first = accepted.load(std::sync::atomic::Ordering::SeqCst);
    // Waits jittered from 0.25, 0.5, 1, 2 s between 0.1 s connections:
    // at most five more in 4 s. Starting over at 250 ms gave about ten.
    // That upper bound is what proves the backoff, and a slow machine can
    // only lower the count; that it reconnects at all is waited for below.
    tokio::time::sleep_until(first + Duration::from_secs(4)).await;
    let more = accepted.load(std::sync::atomic::Ordering::SeqCst) - at_first;
    assert!(more <= 5, "{more} reconnects in 4 s");
    accepted_at_least(&accepted, at_first + 2).await;
    daemon.shutdown().await;
}

/// #245: a rate-limited auth's `retry_after_ms` is waited out, not just
/// the backoff (relay.md).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rate_limited_auth_waits_for_retry_after() {
    watchdog();
    // Two auths an hour: the third attempt is refused with a retry_after
    // of about 30 minutes.
    let (_dir, _relay, accepted, daemon) = short_lived_relay("retry-after-b", 2).await;
    let refused = accepted_at_least(&accepted, 3).await;
    // The backoff alone would try again within about 2 s.
    tokio::time::sleep_until(refused + Duration::from_secs(3)).await;
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "tried again before retry_after"
    );
    daemon.shutdown().await;
}

// ---------- one requester per shared agent (#283) ----------

/// Start B with or without `[sharing] multiple_requesters`.
async fn start_b_sharing(b_dir: &Path, fake: &FakeAdapter, multiple: bool) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.sharing.multiple_requesters = multiple;
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    d
}

/// `grant.issue` for `peer` through the command queue: the command's result.
async fn issue_for(b_dir: &Path, peer: &DeviceId) -> Value {
    // Tied as `batonly grant issue` ties it: to the live grant, or new.
    let live = batonly_connector::daemon::list_grants(b_dir)
        .unwrap()
        .into_iter()
        .find_map(|(p, g)| (&p == peer).then_some(g));
    let out = submit_command(
        b_dir,
        &json!({"op": "grant.issue", "peer": peer, "spec": common::tied(live, auto_spec())}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    v
}

fn live(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> bool {
    h.grant_for(peer)
        .unwrap()
        .is_some_and(|g| g.status == GrantStatus::Active)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_requester_is_refused_until_the_first_is_revoked() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("one-b"), scratch("one-a"), scratch("one-c"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_sharing(&b_dir, &fake, false).await;
    let h = daemon.handle();
    assert_eq!(h.sharing_warning(), None);

    let v = issue_for(&b_dir, &a_id).await;
    assert_eq!(v["ok"], true, "{v}");

    // A second requester device: refused, saying why and how to opt in,
    // and nothing is provisioned, stored or sent for it.
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    let err = v["error"].as_str().unwrap();
    assert!(
        err.contains("one shared agent serves one requester"),
        "{err}"
    );
    assert!(
        err.contains("[sharing] multiple_requesters = true"),
        "{err}"
    );
    assert!(
        err.contains(&format!("batonly grant revoke {a_id}")),
        "{err}"
    );
    assert!(h.grant_for(&c_id).unwrap().is_none());
    assert!(!fake.provisioned_peers().contains(&c_id));

    // The same requester is re-granted (a new revision of its grant).
    let v = issue_for(&b_dir, &a_id).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["grant"]["revision"], 2, "{v}");

    // Revoking A's grant frees the agent for C, and then A is the second
    // requester.
    h.revoke_grant(&a_id, "done").await.unwrap();
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(live(&h, &c_id));
    let v = issue_for(&b_dir, &a_id).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(!live(&h, &a_id));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_opt_in_a_second_requester_is_granted_and_old_pairs_are_kept() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir, d_dir) = (
        scratch("optin-b"),
        scratch("optin-a"),
        scratch("optin-c"),
        scratch("optin-d"),
    );
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let (_, d_id) = pair(&relay, &b_dir, &d_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));

    // With `[sharing] multiple_requesters = true`: both are granted.
    let daemon = start_b_sharing(&b_dir, &fake, true).await;
    for p in [&a_id, &c_id] {
        let v = issue_for(&b_dir, p).await;
        assert_eq!(v["ok"], true, "{v}");
    }
    assert_eq!(daemon.handle().sharing_warning(), None);
    daemon.shutdown().await;

    // Without it (the opt-in removed, or grants from before the rule): the
    // two grants are kept and served, the connector warns at start, each
    // is renewed, and no further requester is granted.
    let daemon = start_b_sharing(&b_dir, &fake, false).await;
    let h = daemon.handle();
    let w = h
        .sharing_warning()
        .expect("a warning about the shared agent");
    assert!(w.contains("agent research"), "{w}");
    assert!(
        w.contains(&a_id.to_string()) && w.contains(&c_id.to_string()),
        "{w}"
    );
    assert!(w.contains("[sharing] multiple_requesters = true"), "{w}");
    assert!(live(&h, &a_id) && live(&h, &c_id));
    for p in [&a_id, &c_id] {
        let v = issue_for(&b_dir, p).await;
        assert_eq!(v["ok"], true, "{v}");
    }
    let v = issue_for(&b_dir, &d_id).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(live(&h, &a_id) && live(&h, &c_id));
    assert!(h.grant_for(&d_id).unwrap().is_none());
    daemon.shutdown().await;
}

/// A revocation that started and did not finish (stored revoked, still
/// pending) keeps the agent: `grant list` shows the grant as revoking, a
/// second requester is refused saying so, and `grant revoke` drives the
/// revocation again and frees the agent (#283).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_revocation_holds_the_agent_until_grant_revoke_finishes_it() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("stuck-b"), scratch("stuck-a"), scratch("stuck-c"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // A tick too slow to finish the revocation by itself during the test.
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_secs(3600);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    let h = daemon.handle();
    let v = issue_for(&b_dir, &a_id).await;
    assert_eq!(v["ok"], true, "{v}");
    // The first tick runs as soon as the daemon is ready and would finish
    // the revocation set up below; the next is an hour away.
    poll_until("the first tick", Duration::from_millis(10), || {
        h.passes() >= 1
    })
    .await;

    // Step 1 of a revocation, then nothing: as after a store, audit or
    // signing failure part way.
    let g = h.grant_for(&a_id).unwrap().unwrap();
    let mut revoked = g.clone();
    revoked.status = GrantStatus::Revoked;
    revoked.revision += 1;
    let (b_ident, _) = DataDir::new(&b_dir).identity(Timestamp::now()).unwrap();
    let revoked = revoked.sign(b_ident.device.signing_key()).unwrap();
    h.orchestrator()
        .store()
        .begin_revocation(&revoked, "stuck")
        .unwrap();

    let listed = batonly_connector::daemon::list_grants(&b_dir).unwrap();
    assert!(
        listed
            .iter()
            .any(|(p, g)| p == &a_id && g.status == GrantStatus::Revoked)
    );
    let view = batonly_connector::daemon::sharing_grants(&b_dir).unwrap();
    assert!(
        view.is_revoking(&g.grant_id),
        "grant list shows it as revoking"
    );

    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    let err = v["error"].as_str().unwrap();
    assert!(err.contains("its revocation is still finishing"), "{err}");
    assert!(err.contains("shows the grant as revoking"), "{err}");
    assert!(
        err.contains(&format!("batonly grant revoke {a_id}")),
        "{err}"
    );

    // `grant revoke` takes the revoked-but-pending grant and finishes it.
    let out = submit_command(
        &b_dir,
        &json!({"op": "grant.revoke", "peer": a_id, "reason": "again"}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["resumed"], true, "{v}");
    assert!(
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
    );
    let view = batonly_connector::daemon::sharing_grants(&b_dir).unwrap();
    assert!(!view.is_revoking(&g.grant_id));

    // Finished: the agent is free, and revoking again is refused.
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], true, "{v}");
    let out = submit_command(
        &b_dir,
        &json!({"op": "grant.revoke", "peer": a_id, "reason": "again"}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(v) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(v["ok"], false, "{v}");
    daemon.shutdown().await;
}

fn state_is(r: &Requester, local: &str, want: TaskState) -> bool {
    r.store()
        .task(local)
        .unwrap()
        .is_some_and(|t| t.state == Some(want))
}

fn a_reason(a: &A, local: &str) -> Option<String> {
    a.req.store().task(local).unwrap().unwrap().reason
}

/// #388: B sees A's running task (who, what A asked, mode, payer) with
/// `activity`, stops it through the command queue as `batonly connector
/// stop` does, and A gets `canceled_by_provider`; the task is then in the
/// recent list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_sees_activity_and_stops_one_task_through_the_queue() {
    use batonly_connector::daemon::activity::{ActivityQuery, Payer, activity};
    use batonly_connector::daemon::control::{self, Submitted};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("activity-b"), scratch("activity-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "Take your time\u{200b}");
    a.until("WORKING", |r| state_is(r, &local, TaskState::Working))
        .await;

    let now = Timestamp::now();
    let act = activity(&b_dir, ActivityQuery::default(), now).unwrap();
    assert!(act.connector_running);
    assert_eq!(act.sharing_paused_since, None);
    assert!(act.waiting.is_empty() && act.recent.is_empty(), "{act:?}");
    let [seen] = act.running.as_slice() else {
        panic!("{act:?}")
    };
    assert_eq!(seen.requester, a_id);
    assert!(
        seen.requester_label.starts_with("\"Alex's laptop\" ("),
        "{seen:?}"
    );
    assert_eq!(seen.agent_id, "research");
    assert_eq!(seen.mode, 1);
    assert_eq!(seen.payer, Payer::Provider);
    assert_eq!(seen.state, "TASK_STATE_WORKING");
    assert_eq!(
        seen.text, "Take your time⟨U+200B⟩",
        "escaped as approvals are"
    );
    assert_eq!(seen.hidden, 1);
    assert_eq!(seen.spend_usd, None);
    let task_id = seen.task_id.clone();

    let out = control::stop_task(&b_dir, &task_id, T, |_| {})
        .await
        .unwrap();
    let Submitted::Done(stopped) = out else {
        panic!("{out:?}")
    };
    assert_eq!(stopped.task_id, task_id);
    assert_eq!(stopped.state, "TASK_STATE_CANCELED");
    assert_eq!(stopped.reason.as_deref(), Some("canceled_by_provider"));
    assert!(stopped.runtime_stopped);
    assert_eq!(fake.cancel_calls().len(), 1, "the runtime was stopped");
    a.until("CANCELED", |r| state_is(r, &local, TaskState::Canceled))
        .await;
    assert_eq!(
        a_reason(&a, &local).as_deref(),
        Some("canceled_by_provider")
    );

    let act = activity(&b_dir, ActivityQuery::default(), Timestamp::now()).unwrap();
    assert!(act.running.is_empty(), "{act:?}");
    assert_eq!(act.recent.len(), 1, "{act:?}");
    assert_eq!(
        act.recent[0].reason.as_deref(),
        Some("canceled_by_provider")
    );
    assert!(act.recent[0].ended_at.is_some());
    // Outside the window, or a limit of none: not listed.
    let none = ActivityQuery {
        recent_limit: 0,
        ..ActivityQuery::default()
    };
    assert!(
        activity(&b_dir, none, Timestamp::now())
            .unwrap()
            .recent
            .is_empty()
    );
    let later = Timestamp::now().plus_seconds(2 * 3600);
    let hour = ActivityQuery {
        recent_hours: 1,
        ..ActivityQuery::default()
    };
    assert!(activity(&b_dir, hour, later).unwrap().recent.is_empty());

    // Stopping it again answers what the first stop did (the stored
    // flags, marked as already done); a task that does not exist is
    // refused.
    let out = control::stop_task(&b_dir, &task_id, T, |_| {})
        .await
        .unwrap();
    let Submitted::Done(again) = out else {
        panic!("{out:?}")
    };
    assert!(again.already_stopped, "{again:?}");
    assert_eq!(again.reason.as_deref(), Some("canceled_by_provider"));
    let out = control::stop_task(&b_dir, "nope", T, |_| {}).await.unwrap();
    let Submitted::Refused(e) = out else {
        panic!("{out:?}")
    };
    assert!(e.contains("no task nope"), "{e}");
    daemon.shutdown().await;
}

/// #389: "Stop sharing now" cancels the running task (`sharing_paused`),
/// refuses new ones with that reason, keeps the grant, and holds across a
/// restart; paused with the connector stopped, the connector starts paused
/// and cancels the task the runtime kept instead of reattaching it;
/// resume admits again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_sharing_cancels_refuses_and_survives_a_restart() {
    use batonly_connector::daemon::CommandState;
    use batonly_connector::daemon::activity::{ActivityQuery, activity, sharing_paused};
    use batonly_connector::daemon::control::{self, Submitted};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("pause-b"), scratch("pause-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_restart_behaviour(RestartBehaviour::Keep);
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let first = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| state_is(r, &first, TaskState::Working))
        .await;
    let b_task = activity(&b_dir, ActivityQuery::default(), Timestamp::now())
        .unwrap()
        .running[0]
        .task_id
        .clone();

    let out = control::pause_sharing(&b_dir, T, |_| {}).await.unwrap();
    let Submitted::Done(p) = out else {
        panic!("{out:?}")
    };
    assert!(!p.already_paused);
    assert_eq!(p.canceled, [b_task]);
    assert_eq!(sharing_paused(&b_dir).unwrap(), Some(p.since));
    assert_eq!(fake.cancel_calls().len(), 1);
    a.until("CANCELED", |r| state_is(r, &first, TaskState::Canceled))
        .await;
    assert_eq!(a_reason(&a, &first).as_deref(), Some("sharing_paused"));
    let refused = |a: &A, local: &str| a_reason(a, local).as_deref() == Some("sharing_paused");
    let second = send(&mut a, &b, "And another");
    a.until("REJECTED", |r| state_is(r, &second, TaskState::Rejected))
        .await;
    assert!(refused(&a, &second));
    // The grant is kept.
    assert_eq!(
        daemon.handle().grant_for(&a_id).unwrap().unwrap().status,
        GrantStatus::Active
    );

    // Across a restart.
    daemon.shutdown().await;
    let daemon = start_b(&b_dir, &fake).await;
    let act = activity(&b_dir, ActivityQuery::default(), Timestamp::now()).unwrap();
    assert_eq!(act.sharing_paused_since, Some(p.since));
    let third = send(&mut a, &b, "After the restart");
    a.until("REJECTED", |r| state_is(r, &third, TaskState::Rejected))
        .await;
    assert!(refused(&a, &third));
    let out = control::resume_sharing(&b_dir, T, |_| {}).await.unwrap();
    assert_eq!(out, Submitted::Done(control::Resumed { was_paused: true }));
    assert_eq!(sharing_paused(&b_dir).unwrap(), None);

    // Running again; the connector dies mid-task and B pauses while it is
    // stopped: it starts paused and cancels the task the runtime kept.
    fake.script(Behaviour::Block);
    let fourth = send(&mut a, &b, "One more");
    a.until("WORKING", |r| state_is(r, &fourth, TaskState::Working))
        .await;
    daemon.kill().await;
    fake.restart(0);
    let out = control::pause_sharing(&b_dir, Duration::ZERO, |_| {})
        .await
        .unwrap();
    assert_eq!(out, Submitted::Queued(CommandState::NotRunning));
    assert!(sharing_paused(&b_dir).unwrap().is_some());
    let daemon = start_b(&b_dir, &fake).await;
    let report = daemon.handle().last_reconcile().unwrap();
    assert_eq!(report.paused_canceled.len(), 1, "{report:?}");
    assert!(report.reattached.is_empty(), "{report:?}");
    a.until("CANCELED", |r| state_is(r, &fourth, TaskState::Canceled))
        .await;
    assert!(refused(&a, &fourth));

    let out = control::resume_sharing(&b_dir, T, |_| {}).await.unwrap();
    assert!(matches!(out, Submitted::Done(_)), "{out:?}");
    fake.script(Behaviour::complete_text("done"));
    let fifth = send(&mut a, &b, "Now it runs");
    a.until("COMPLETED", |r| completed(r, &fifth)).await;
    daemon.shutdown().await;
}

/// #389 review H1: a task still queued (`SUBMITTED`, the runtime warming
/// up) when the connector stops, and a pause written while it is stopped:
/// at the next start the runtime never gets the task, and A is told
/// `sharing_paused`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_never_reaches_the_runtime_after_a_pause_while_stopped() {
    use batonly_connector::daemon::CommandState;
    use batonly_connector::daemon::control::{self, Submitted};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("pausequeued-b"), scratch("pausequeued-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    // The runtime warms up from here on: the task stays SUBMITTED.
    fake.restart(1_000_000);
    let local = send(&mut a, &b, "Queued");
    a.until("SUBMITTED", |r| state_is(r, &local, TaskState::Submitted))
        .await;
    daemon.kill().await;
    let out = control::pause_sharing(&b_dir, Duration::ZERO, |_| {})
        .await
        .unwrap();
    assert_eq!(out, Submitted::Queued(CommandState::NotRunning));
    fake.restart(0);
    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(
        daemon
            .handle()
            .last_reconcile()
            .unwrap()
            .paused_canceled
            .len(),
        1
    );
    a.until("CANCELED", |r| state_is(r, &local, TaskState::Canceled))
        .await;
    assert_eq!(a_reason(&a, &local).as_deref(), Some("sharing_paused"));
    assert!(fake.submissions().is_empty(), "the runtime never got it");
    daemon.shutdown().await;
}

/// A `tunnel.offer` through the daemon's receive path: its `stream_secret`
/// is taken out before the inbox stores the payload, so it reaches no file
/// under B's data directory (mode3.md § 2.2). The offer itself is refused
/// (no Mode 3 attempt exists), and the envelope is still committed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_offers_stream_secret_never_reaches_bs_disk() {
    use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
    use batonly_core::types::b64u_encode;
    watchdog();

    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("offer-b"), scratch("offer-a"));
    let (b, _) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;

    let secret = [0xa7_u8; 32];
    let secret_b64 = b64u_encode(secret);
    let host_key = b64u_encode(
        ed25519_dalek::SigningKey::from_bytes(&[7; 32])
            .verifying_key()
            .to_bytes(),
    );
    let now = Timestamp::now();
    let body = json!({
        "task_id": "019a7a3e-4000-7000-8000-0000000000aa",
        "tunnel_id": "019a7a3e-4000-7000-8000-0000000000bb",
        "stream_secret": secret_b64,
        "host_key": host_key,
        "expires_at": now.plus_seconds(3600),
    });
    let a_dd = DataDir::new(&a_dir);
    let (a_ident, _) = a_dd.identity(now).unwrap();
    let rec = a_dd.load_peer(&b).unwrap().unwrap().record;
    let env = seal_payload(
        &SealParams {
            sender: &a_ident.device,
            to: &b,
            recipient_enc_pk: &rec.enc_pk(),
            id: new_envelope_id(now).unwrap(),
            ts: u64::try_from(now.unix_millis()).unwrap(),
            ttl: 600,
        },
        &Payload::new(901, "tunnel.offer", body.as_object().unwrap().clone()),
    )
    .unwrap()
    .to_value();
    let h = daemon.handle();
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    // Acted on (and refused: no attempt asked for it).
    let deadline = tokio::time::Instant::now() + T;
    while !h.wire().pending_inbox().unwrap().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the offer was not acted on"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    daemon.shutdown().await;

    let mut stack = vec![b_dir.clone()];
    let mut scanned = 0;
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                scanned += 1;
                for needle in [secret_b64.as_bytes(), secret.as_slice()] {
                    assert!(
                        !bytes.windows(needle.len()).any(|w| w == needle),
                        "the stream secret is in {}",
                        p.display()
                    );
                }
            }
        }
    }
    assert!(scanned > 0);
}

/// `tunnel.*` from a pair B does not hold as own-device is dropped before
/// anything else (mode3.md § 2.2): nothing is sealed in answer, and an
/// offer's stream secret is taken and dropped, not left held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tunnel_messages_from_a_pair_not_held_seal_nothing() {
    use batonly_core::types::b64u_encode;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("tunnel-unheld-b"), scratch("tunnel-unheld-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert!(!h.holds_own_device(&a_id));
    let sealed = h.wire().sent_kinds(&a_id).unwrap().len();

    let (task_id, tunnel_id) = (
        "019a7a3e-4000-7000-8000-0000000000aa",
        "019a7a3e-4000-7000-8000-0000000000bb",
    );
    let key = || {
        b64u_encode(
            ed25519_dalek::SigningKey::from_bytes(&[7; 32])
                .verifying_key()
                .to_bytes(),
        )
    };
    let sent = [
        (
            "tunnel.offer",
            json!({"task_id": task_id, "tunnel_id": tunnel_id,
                   "stream_secret": b64u_encode([0xa7_u8; 32]), "host_key": key(),
                   "expires_at": Timestamp::now().plus_seconds(3600)}),
        ),
        (
            "tunnel.close",
            json!({"task_id": task_id, "tunnel_id": tunnel_id, "reason": "task_ended"}),
        ),
        (
            "tunnel.request",
            json!({"task_id": task_id, "client_key": key()}),
        ),
    ];
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    for (n, (kind, body)) in sent.into_iter().enumerate() {
        let env = seal_to(&a_key, &b, &b_enc, 10_000 + n as u64, kind, body);
        assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted, "{kind}");
    }
    until_b("all acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert_eq!(h.held_stream_secrets(), 0, "the offer's secret is not held");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        h.wire().sent_kinds(&a_id).unwrap().len(),
        sealed,
        "nothing sealed in answer"
    );
    daemon.shutdown().await;
}

// ---------- payloads that can never be sent ----------

/// A `SendMessage` body from A naming `grant_id`, with JSON-RPC `id`.
fn send_message_body(rpc_id: &str, grant_id: &str) -> Value {
    json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {"jsonrpc": "2.0", "id": rpc_id, "method": "SendMessage",
                "params": {"message": {"messageId": batonly_connector::ids::new_id(),
                                       "contextId": "c", "role": "ROLE_USER",
                                       "parts": [{"text": "x"}]}}},
        "task": {"grant_id": grant_id, "grant_revision": 1, "agent_id": "research",
                 "skill_id": "summarise", "mode": 1}
    })
}

/// No outbound payload is left queued on B.
fn b_outbox_empty(h: &batonly_connector::daemon::DaemonHandle) -> bool {
    h.orchestrator()
        .store()
        .pending_outbound()
        .unwrap()
        .is_empty()
}

/// An answer larger than an envelope holds is replaced by a short one, and
/// the connector goes on answering.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_too_large_for_an_envelope_does_not_stop_the_connector() {
    use batonly_core::envelope::{MAX_PLAINTEXT_BYTES, Payload};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("unsendable-b"), scratch("unsendable-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Still here."));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;

    // A request whose answer is larger than an envelope holds.
    let unknown_grant = "019a7a3e-4000-7000-8000-00000000dead";
    let as_map = |v: Value| match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    };
    let base = Payload::new(
        10_000,
        "a2a.request",
        as_map(send_message_body("", unknown_grant)),
    )
    .to_vec()
    .len();
    let body = send_message_body(&"A".repeat(MAX_PLAINTEXT_BYTES - base), unknown_grant);
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let env = seal_to(&a_key, &b, &b_enc, 10_000, "a2a.request", body);
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);

    // A real task, acted on after that request, still goes through both
    // ways.
    let local = send(&mut a, &b, "Still there?");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert!(b_outbox_empty(&h));
    daemon.shutdown().await;
}

/// Only usable encryption keys are pinned, and the connector goes on
/// answering the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unusable_encryption_key_is_not_pinned() {
    use batonly_core::crypto::EncKeyStatement;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("weakkey-b"), scratch("weakkey-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Still here."));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let pinned = DataDir::new(&b_dir)
        .load_peer(&a_id)
        .unwrap()
        .unwrap()
        .record
        .enc_key;

    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let st = EncKeyStatement::sign(&a_key, &[0u8; 32], Timestamp::now());
    let env = seal_to(
        &a_key,
        &b,
        &b_enc,
        10_000,
        "identity.update",
        json!({"enc_key": st.to_value()}),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);

    let local = send(&mut a, &b, "Still there?");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    let now_pinned = DataDir::new(&b_dir)
        .load_peer(&a_id)
        .unwrap()
        .unwrap()
        .record
        .enc_key;
    assert_eq!(now_pinned, pinned);
    assert!(b_outbox_empty(&h));
    daemon.shutdown().await;
}

/// A payload an earlier run left queued that can never be sent is cleared
/// when the connector starts, and what is behind it goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_payload_from_an_earlier_run_is_cleared_at_start() {
    use batonly_connector::outbox::{Outbound, OutboxMessage};
    use batonly_core::a2a::JsonRpcResponse;
    use batonly_core::envelope::MAX_PLAINTEXT_BYTES;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("leftover-b"), scratch("leftover-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Still here."));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;

    // Queued answers as an earlier build may have left them: one larger
    // than an envelope holds, then an ordinary one.
    {
        let store = batonly_connector::store::TaskStore::open(
            &b_dir.join("connector").join("tasks.sqlite"),
        )
        .unwrap();
        let answer = |rpc_id: &str| OutboxMessage {
            id: batonly_connector::ids::new_id(),
            recipient: a_id.clone(),
            reply_to: None,
            payload: Outbound::Response {
                rpc: JsonRpcResponse::ok(json!(rpc_id), json!({})),
            },
        };
        store
            .enqueue(
                Timestamp::now(),
                &[answer(&"A".repeat(MAX_PLAINTEXT_BYTES)), answer("r-2")],
            )
            .unwrap();
        assert_eq!(store.pending_outbound().unwrap().len(), 2);
    }

    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    until_b("the queue drains", || b_outbox_empty(&h)).await;
    let local = send(&mut a, &b, "Still there?");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    daemon.shutdown().await;
}

// ---------- re-verification (pairing.md § Re-verifying an existing pair) ----------

/// A starts a re-verification and syncs until `cond` holds on B's view.
async fn a_until_b_view(
    a: &mut A,
    h: &batonly_connector::daemon::DaemonHandle,
    a_id: &DeviceId,
    what: &str,
    mut cond: impl FnMut(&batonly_connector::daemon::reverify::ReverifyView) -> bool,
) -> batonly_connector::daemon::reverify::ReverifyView {
    let mut got = None;
    a.until(what, |_| {
        got = h.reverify_view(a_id).filter(|v| cond(v));
        got.is_some()
    })
    .await;
    got.unwrap()
}

/// The words A shows for B, once it shows them.
fn a_words(a: &A, b: &DeviceId) -> Option<Vec<String>> {
    match a.req.reverify_view(b)?.stage {
        batonly_client::model::ReverifyStage::Compare { words, .. } => Some(words),
        _ => None,
    }
}

/// A's user asks to re-verify; B's connector lists the request and sends
/// nothing until B's user answers (`reverify.respond`, a person's
/// command). Then both show the same fresh words and both users tap Match:
/// B's pin is verified with version 2. Answers bound to another session or
/// to other words are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_re_verification_waits_for_bs_user_and_a_match_verifies() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-match-b"), scratch("rv-match-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut a = A::open(&a_dir).await;

    a.req.reverify_start(&b).unwrap();
    let prompt = a_until_b_view(&mut a, &h, &a_id, "B lists the request", |v| {
        v.stage == Stage::Prompt
    })
    .await;
    // Nobody at B answered: nothing goes out, however long it waits.
    for _ in 0..5 {
        a.until("a moment", |_| true).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .iter()
            .any(|k| k.starts_with("pair.verify.")),
        "B's connector answered on its own"
    );
    assert_eq!(h.reverify_view(&a_id).unwrap().stage, Stage::Prompt);
    // An answer for another session is refused.
    let other = batonly_core::envelope::new_envelope_id(Timestamp::now()).unwrap();
    assert!(h.reverify_respond(&a_id, &other, true).is_err());

    // B's user accepts (`batonly pair verify --respond`).
    let session: Uuid7 = prompt.session.parse().unwrap();
    let out = submit_command(
        &b_dir,
        &json!({"op": "reverify.respond", "peer": a_id, "session": session, "accept": true}),
        T,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(answered) = out else {
        panic!("the daemon did not run the command")
    };
    assert_eq!(answered["ok"], true, "{answered}");
    let shown = a_until_b_view(&mut a, &h, &a_id, "B shows the words", |v| {
        matches!(v.stage, Stage::Compare { .. })
    })
    .await;
    a.until("A shows the words", |r| {
        matches!(
            r.reverify_view(&b).map(|v| v.stage),
            Some(batonly_client::model::ReverifyStage::Compare { .. })
        )
    })
    .await;
    let Stage::Compare { words, .. } = shown.stage else {
        unreachable!()
    };
    assert_eq!(Some(words.clone()), a_words(&a, &b), "the same words");
    let mut wrong = words.clone();
    // Not a swap: two neighbouring words can be the same, and then a swap
    // would be the right answer.
    wrong[0] = format!("{}-not", words[0]);
    assert!(
        h.reverify_decide(&a_id, &session, true, &wrong)
            .await
            .is_err()
    );

    // Both users tap Match.
    let (view, grant) = h
        .reverify_decide(&a_id, &session, true, &words)
        .await
        .unwrap();
    assert!(grant.unwrap().is_none());
    assert!(
        matches!(view.stage, Stage::Done { ref outcome, flagged: false, .. } if outcome == "match")
    );
    {
        let s = a.req.reverify_view(&b).unwrap().session;
        a.req.reverify_decide(&b, &s, true).unwrap();
    }
    a.until("A done", |r| {
        matches!(
            r.reverify_view(&b).map(|v| v.stage),
            Some(batonly_client::model::ReverifyStage::Done { .. })
        )
    })
    .await;
    let pin = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    assert!(pin.record.safety_code_verified);
    assert_eq!(pin.record.safety_code_version, 2);
    assert!(pin.record.safety_code_verified_at.is_some());
    assert_eq!(pin.record.safety_code.to_string(), words.join(" "));
    assert!(
        h.wire()
            .meta_prefixed("reverify_nonce/")
            .unwrap()
            .is_empty()
    );
    daemon.shutdown().await;
}

/// B's user says the words don't match: B flags the pair and ends its
/// running task (`peer_unverified`). Its grant stays, but admission refuses
/// A's new task (`peer_unverified`) and B cannot re-issue the grant. A re-verification that matches clears it,
/// and tasks run again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mismatch_flags_the_pair_and_admission_refuses_until_it_matches() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-mismatch-b"), scratch("rv-mismatch-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    fake.script(Behaviour::complete_text("After."));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    issue_grant_via_cli(&b_dir, &a_id).await;
    let mut a = A::open(&a_dir).await;
    a.until("the grant and the card", |r| {
        r.grant(&b).unwrap().is_some() && !r.cards(&b).unwrap().is_empty()
    })
    .await;

    let run = async |a: &mut A, matched: bool| {
        a.req.reverify_start(&b).unwrap();
        let prompt =
            a_until_b_view(a, &h, &a_id, "the request", |v| v.stage == Stage::Prompt).await;
        let session: Uuid7 = prompt.session.parse().unwrap();
        h.reverify_respond(&a_id, &session, true).unwrap();
        let shown = a_until_b_view(a, &h, &a_id, "the words", |v| {
            v.session == session.as_str() && matches!(v.stage, Stage::Compare { .. })
        })
        .await;
        let Stage::Compare { words, .. } = shown.stage else {
            unreachable!()
        };
        let (_, grant) = h
            .reverify_decide(&a_id, &session, matched, &words)
            .await
            .unwrap();
        assert!(grant.unwrap().is_none());
        a.until("A shows the words", |r| a_words_in(r, &b)).await;
        // A's user sees matching words: only B's answer flags B's record.
        {
            let s = a.req.reverify_view(&b).unwrap().session;
            a.req.reverify_decide(&b, &s, true).unwrap();
        }
        a.until("the result sent", |_| true).await;
    };

    // A task runs when the check fails.
    let running = send(&mut a, &b, "Take your time");
    a.until("WORKING", |r| {
        r.store()
            .task(&running)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;

    run(&mut a, false).await;
    // B's user said the words don't match: the pair's open task ends.
    until_b("the running task canceled", || {
        canceled_reasons(&h) == ["peer_unverified"]
    })
    .await;
    let pin = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    assert!(!pin.record.safety_code_verified);
    let Stage::Done { flagged, .. } = h.reverify_view(&a_id).unwrap().stage else {
        panic!("ended")
    };
    assert!(flagged);
    // The grant is kept, unusable.
    assert_eq!(
        h.grant_for(&a_id).unwrap().unwrap().status,
        GrantStatus::Active
    );
    let refused = h
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("unverified"), "{refused}");
    let local = send(&mut a, &b, "Refused");
    a.until("REJECTED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Rejected))
    })
    .await;
    assert!(rejected_reasons(&h).contains(&"peer_unverified".to_owned()));
    assert_eq!(fake.submissions().len(), 1, "only the first task ran");

    // Re-verified: tasks run again.
    run(&mut a, true).await;
    assert!(
        DataDir::new(&b_dir)
            .load_peer(&a_id)
            .unwrap()
            .unwrap()
            .record
            .safety_code_verified
    );
    let local = send(&mut a, &b, "Runs");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    daemon.shutdown().await;
}

fn a_words_in(r: &Requester, b: &DeviceId) -> bool {
    matches!(
        r.reverify_view(b).map(|v| v.stage),
        Some(batonly_client::model::ReverifyStage::Compare { .. })
    )
}

/// B presents at most 3 requests per peer a day, counted on disk so a
/// restart does not reset it: the 4th is answered `rate_limited` and never
/// listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_lists_three_requests_a_day_across_a_restart() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-limit-b"), scratch("rv-limit-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut daemon = start_b(&b_dir, &fake).await;
    let mut a = A::open(&a_dir).await;
    for i in 0..3 {
        if i == 2 {
            daemon.kill().await;
            daemon = start_b(&b_dir, &fake).await;
        }
        let h = daemon.handle();
        a.req.reverify_start(&b).unwrap();
        let p = a_until_b_view(&mut a, &h, &a_id, "the request", |v| {
            v.stage == Stage::Prompt
        })
        .await;
        // B's user declines.
        h.reverify_respond(&a_id, &p.session.parse().unwrap(), false)
            .unwrap();
        a.until("declined", |r| {
            matches!(
                r.reverify_view(&b).map(|v| v.stage),
                Some(batonly_client::model::ReverifyStage::Done { ref outcome, .. }) if outcome == "declined"
            )
        })
        .await;
        let done = a
            .req
            .reverify_view(&b)
            .expect("the declined session's view");
        a.req
            .reverify_dismiss_session(&b, &done.session)
            .expect("a finished session is dismissed");
    }
    let h = daemon.handle();
    a.req.reverify_start(&b).unwrap();
    a.until("rate limited", |r| {
        matches!(
            r.reverify_view(&b).map(|v| v.stage),
            Some(batonly_client::model::ReverifyStage::Done { ref outcome, .. }) if outcome == "rate_limited"
        )
    })
    .await;
    assert!(
        h.reverify_view(&a_id)
            .is_none_or(|v| v.stage != Stage::Prompt),
        "not listed"
    );
    let log = DataDir::new(&b_dir)
        .load_presented(Timestamp::now())
        .unwrap();
    assert_eq!(log.count(&a_id, Timestamp::now()), 3);
    // Declining changes nothing.
    assert!(
        DataDir::new(&b_dir)
            .load_peer(&a_id)
            .unwrap()
            .unwrap()
            .record
            .safety_code_verified
    );
    daemon.shutdown().await;
}

/// B's user accepted (its nonce is out) and the connector stops before the
/// reveal: the next start ends the session as incomplete, flags the pair
/// and tells A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_with_bs_nonce_out_flags_the_pair() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-restart-b"), scratch("rv-restart-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut a = A::open(&a_dir).await;
    a.req.reverify_start(&b).unwrap();
    let p = a_until_b_view(&mut a, &h, &a_id, "the request", |v| {
        v.stage == Stage::Prompt
    })
    .await;
    // A stops reading before B answers, so no reveal comes.
    let session: Uuid7 = p.session.parse().unwrap();
    h.reverify_respond(&a_id, &session, true).unwrap();
    assert_eq!(
        h.wire()
            .meta(&format!("reverify_nonce/{a_id}"))
            .unwrap()
            .as_deref(),
        Some(session.as_str())
    );
    daemon.kill().await;

    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let pin = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    assert!(!pin.record.safety_code_verified, "flagged");
    assert!(
        h.wire()
            .meta_prefixed("reverify_nonce/")
            .unwrap()
            .is_empty()
    );
    let Stage::Done {
        outcome, flagged, ..
    } = h.reverify_view(&a_id).unwrap().stage
    else {
        panic!("ended")
    };
    assert_eq!(outcome, "incomplete");
    assert!(flagged);
    assert!(
        h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .ends_with(&["pair.verify.result".to_owned()])
    );
    // A hears that the check failed on B's side.
    a.until("A told", |r| {
        r.reverify_view(&b).is_some_and(|v| {
            matches!(v.stage, batonly_client::model::ReverifyStage::Done { .. })
                || v.peer_warning.is_some()
        })
    })
    .await;
    daemon.shutdown().await;
}

/// A re-verification command that waited in the queue longer than a person
/// waits for it (the connector was stopped or busy) is dropped, not acted
/// on later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_re_verification_command_is_dropped() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-stale-b"), scratch("rv-stale-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let n = h
        .wire()
        .enqueue_command(
            &json!({"op": "reverify.start", "peer": a_id}),
            Timestamp::now().plus_seconds(-120),
        )
        .unwrap();
    let mut result = None;
    poll_until("the command answered", Duration::from_millis(50), || {
        result = h.wire().command_result(n).unwrap();
        result.is_some()
    })
    .await;
    let result = result.unwrap();
    assert_eq!(result["ok"], false, "{result}");
    assert!(
        result["error"].as_str().unwrap().contains("too long"),
        "{result}"
    );
    assert!(h.reverify_view(&a_id).is_none(), "nothing started");
    assert!(
        !h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .iter()
            .any(|k| k.starts_with("pair.verify."))
    );
    daemon.shutdown().await;
}

/// Run `body` on B's connector through its command queue, and its answer.
async fn queued_answer(b_dir: &Path, body: Value) -> Value {
    match submit_command(b_dir, &body, T).await.unwrap() {
        CommandOutcome::Done(v) => v,
        CommandOutcome::Queued(_) => panic!("the connector did not run {body}"),
    }
}

/// `reverify.cancel` from B's command queue ends the check B started and A
/// has not answered: B shows it cancelled, A's prompt goes and B's pin is as
/// before. Another session's ID cancels nothing, and a second cancel is
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverify_cancel_from_the_queue_ends_the_check_b_started() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-cancel-b"), scratch("rv-cancel-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut a = A::open(&a_dir).await;
    let before = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();

    let started = queued_answer(&b_dir, json!({"op": "reverify.start", "peer": a_id})).await;
    assert_eq!(started["ok"], true, "{started}");
    let session = started["view"]["session"].as_str().unwrap().to_owned();
    a.until("A shows the request", |r| {
        matches!(
            r.reverify_view(&b).map(|v| v.stage),
            Some(batonly_client::model::ReverifyStage::Prompt)
        )
    })
    .await;

    let other = batonly_core::envelope::new_envelope_id(Timestamp::now()).unwrap();
    let v = queued_answer(
        &b_dir,
        json!({"op": "reverify.cancel", "peer": a_id, "session": other}),
    )
    .await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "command_failed", "{v}");
    assert_eq!(v["reason"], "command_failed", "{v}");
    assert_eq!(h.reverify_view(&a_id).unwrap().stage, Stage::WaitingForPeer);

    let cancel = json!({"op": "reverify.cancel", "peer": a_id, "session": session});
    let v = queued_answer(&b_dir, cancel.clone()).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["view"]["session"], session.as_str(), "{v}");
    let ended = h.reverify_view(&a_id).unwrap();
    assert!(
        matches!(
            ended.stage,
            Stage::Done { ref outcome, by_peer: false, flagged: false, .. }
                if outcome == "cancelled"
        ),
        "{ended:?}"
    );
    // A had not answered: its prompt just goes.
    a.until("A's prompt withdrawn", |r| r.reverify_view(&b).is_none())
        .await;
    let after = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    assert_eq!(
        after.record.safety_code_verified,
        before.record.safety_code_verified
    );

    // Nothing runs now: the same cancel again is refused, the view kept.
    let v = queued_answer(&b_dir, cancel).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "command_failed", "{v}");
    assert_eq!(v["reason"], "command_failed", "{v}");
    assert_eq!(h.reverify_view(&a_id).unwrap().stage, ended.stage);
    daemon.shutdown().await;
}

/// `reverify.cancel` from B's command queue on A's request that B's user
/// has not answered declines it, and A is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverify_cancel_from_the_queue_declines_a_pending_request() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-decline-b"), scratch("rv-decline-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut a = A::open(&a_dir).await;

    a.req.reverify_start(&b).unwrap();
    let prompt = a_until_b_view(&mut a, &h, &a_id, "B lists the request", |v| {
        v.stage == Stage::Prompt
    })
    .await;
    let v = queued_answer(
        &b_dir,
        json!({"op": "reverify.cancel", "peer": a_id, "session": prompt.session}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    let ended = h.reverify_view(&a_id).unwrap();
    assert!(
        matches!(
            ended.stage,
            Stage::Done { ref outcome, by_peer: false, flagged: false, .. }
                if outcome == "declined"
        ),
        "{ended:?}"
    );
    a.until("A shows it declined", |r| {
        matches!(
            r.reverify_view(&b).map(|v| v.stage),
            Some(batonly_client::model::ReverifyStage::Done { ref outcome, by_peer: true, .. })
                if outcome == "declined"
        )
    })
    .await;
    daemon.shutdown().await;
}

/// `reverify.cancel` with no check running is refused and nothing starts or
/// goes out; so is one that names no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverify_cancel_with_none_running_is_refused() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rv-none-b"), scratch("rv-none-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let session = batonly_core::envelope::new_envelope_id(Timestamp::now()).unwrap();

    let v = queued_answer(
        &b_dir,
        json!({"op": "reverify.cancel", "peer": a_id, "session": session}),
    )
    .await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "command_failed", "{v}");
    assert_eq!(v["reason"], "command_failed", "{v}");
    let v = queued_answer(&b_dir, json!({"op": "reverify.cancel", "peer": a_id})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "no_session_named", "{v}");
    assert!(h.reverify_view(&a_id).is_none(), "nothing started");
    assert!(
        !h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .iter()
            .any(|k| k.starts_with("pair.verify."))
    );
    daemon.shutdown().await;
}

// ---------- a pinned encryption key that can't be used ----------

/// Rewrite B's pin of A with an encryption key nothing can be sealed to (a
/// small-order point), signed by A's device key, as an earlier build may
/// have stored it. B's connector must not be running.
fn pin_unusable_key(b_dir: &Path, a_dir: &Path, a: &DeviceId) {
    use batonly_core::crypto::{DeviceKey, EncKeyStatement};
    let (ident, _) = DataDir::new(a_dir).identity(Timestamp::now()).unwrap();
    let a_key = DeviceKey::from_seed(&ident.device.seed());
    let b_dd = DataDir::new(b_dir);
    let mut pin = b_dd.load_peer(a).unwrap().unwrap();
    pin.record.enc_key = EncKeyStatement::sign(&a_key, &[0u8; 32], Timestamp::now());
    assert!(pin.record.enc_key_invalid());
    b_dd.save_peer(&pin).unwrap();
}

/// A pair whose pin of A on B is flagged ([`flagged_pair`]).
struct Flagged {
    _relay: Relay,
    b: DeviceId,
    a_id: DeviceId,
    fake: FakeAdapter,
    daemon: Daemon,
    a: A,
    b_dir: common::Scratch,
    a_dir: common::Scratch,
}

/// Pair, have B grant A, then flag B's pin of A ([`pin_unusable_key`]) and
/// start B again.
async fn flagged_pair(tag: &str) -> Flagged {
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch(&format!("{tag}-b")), scratch(&format!("{tag}-a")));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;
    pin_unusable_key(&b_dir, &a_dir, &a_id);
    let daemon = start_b(&b_dir, &fake).await;
    assert!(daemon.handle().key_invalid(&a_id));
    Flagged {
        _relay: relay,
        b_dir,
        a_dir,
        b,
        a_id,
        fake,
        daemon,
        a,
    }
}

fn count(reasons: &[String], reason: &str) -> usize {
    reasons.iter().filter(|r| *r == reason).count()
}

/// A pin whose encryption key can't be used still loads: B's connector
/// flags it (`key_invalid`), seals nothing to it, refuses its tasks at
/// admission with `peer_key_unusable` (recorded, never sent back), refuses
/// a grant and a re-verification (started or answered) for it, ignores
/// its re-verification request and its `card.list`; the outbox is left
/// empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_key_cant_be_used_needs_pairing_again() {
    watchdog();
    let Flagged {
        b_dir: _b_dir,
        a_dir,
        _relay,
        b,
        a_id,
        fake,
        daemon,
        mut a,
        ..
    } = Box::pin(flagged_pair("keyinvalid")).await;
    fake.script(Behaviour::complete_text("Never run."));
    let h = daemon.handle();
    let sealed_before = h.wire().sent_kinds(&a_id).unwrap();

    // A's task is refused at admission; nothing reaches the runtime and
    // nothing is sealed to A.
    let _local = send(&mut a, &b, "Hello?");
    a.until("B refuses the task", |_| {
        count(&rejected_reasons(&h), "peer_key_unusable") == 1
    })
    .await;
    assert!(fake.submissions().is_empty());
    // A's re-verification request is ignored before the session sees it:
    // B acts on A's payloads in order, so once the task A sent after it
    // is refused, the request was handled.
    a.req.reverify_start(&b).unwrap();
    let _local = send(&mut a, &b, "And now?");
    a.until("B refuses the second task", |_| {
        count(&rejected_reasons(&h), "peer_key_unusable") == 2
    })
    .await;
    assert!(h.reverify_view(&a_id).is_none());
    assert!(fake.submissions().is_empty());
    // A's `card.list` gets no cards back.
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let list = seal_to(&a_key, &b, &b_enc, 10_000, "card.list", json!({}));
    assert_eq!(h.receive_envelope(&list), ReceiveOutcome::Accepted);
    until_b("the card.list acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    // B's user can't grant it, nor start or answer a re-verification.
    let refused = h
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("needs pairing again"), "{refused}");
    assert!(
        refused.contains(&format!("batonly grant revoke {a_id}")),
        "{refused}"
    );
    let refused = h.reverify_start(&a_id).unwrap_err().to_string();
    assert!(refused.contains("needs pairing again"), "{refused}");
    let session = batonly_core::envelope::new_envelope_id(Timestamp::now()).unwrap();
    let refused = h
        .reverify_respond(&a_id, &session, true)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("needs pairing again"), "{refused}");
    assert!(h.reverify_view(&a_id).is_none());

    until_b("B's queue drains", || b_outbox_empty(&h)).await;
    assert_eq!(h.wire().sent_kinds(&a_id).unwrap(), sealed_before);
    assert!(h.wire().pending_outbox().unwrap().is_empty());
    daemon.shutdown().await;
}

/// A valid newer `identity.update` from the flagged device (signed by its
/// pinned device key, naming a usable key) replaces the pin: the flag is
/// gone with no new pairing, and its next task runs and is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_valid_newer_key_from_the_device_clears_the_flag() {
    use batonly_core::crypto::EncKeyStatement;
    watchdog();
    let Flagged {
        a_dir,
        b_dir,
        _relay,
        b,
        a_id,
        fake,
        daemon,
        mut a,
    } = Box::pin(flagged_pair("keyclear")).await;
    fake.script(Behaviour::complete_text("Back again."));
    let h = daemon.handle();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    // A's own current key, in a statement newer than the flagged pin's.
    let (ident, _) = DataDir::new(&a_dir).identity(Timestamp::now()).unwrap();
    let st = EncKeyStatement::sign(
        &a_key,
        &ident.enc_keys.current().secret.public_key(),
        Timestamp::now().plus_seconds(1),
    );
    let env = seal_to(
        &a_key,
        &b,
        &b_enc,
        10_000,
        "identity.update",
        json!({"enc_key": st.to_value()}),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b("the flag cleared", || !h.key_invalid(&a_id)).await;
    assert!(
        !DataDir::new(&b_dir)
            .load_peer(&a_id)
            .unwrap()
            .unwrap()
            .record
            .enc_key_invalid()
    );
    let local = send(&mut a, &b, "Still there?");
    a.until("COMPLETED", |r| completed(r, &local)).await;
    assert!(rejected_reasons(&h).is_empty());
    daemon.shutdown().await;
}

/// A good pin written since the connector last read the peer files (the
/// two paired again) counts at once: `grant issue` re-reads the files when
/// the pin it holds is flagged, so it succeeds without waiting for a tick.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_again_counts_at_once_for_a_grant() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("keyrepair-b"), scratch("keyrepair-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let good = DataDir::new(&b_dir).load_peer(&a_id).unwrap().unwrap();
    pin_unusable_key(&b_dir, &a_dir, &a_id);
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert!(h.key_invalid(&a_id));
    let refused = h
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("needs pairing again"), "{refused}");

    DataDir::new(&b_dir).save_peer(&good).unwrap();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    assert!(!h.key_invalid(&a_id));
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;
}

/// #430 review: pairing again offers no grant over a live one and points
/// B at `grant issue`, because A may have dropped its copy (it unpaired
/// while B was offline). A re-issue with nothing changed is a new revision
/// of the same grant, sent to A, which holds it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchanged_re_issue_reaches_an_a_that_dropped_its_copy() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("resend-b"), scratch("resend-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let first = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    // A drops its copy, as unpairing does.
    a.req
        .store()
        .delete_meta(&format!("requester/grant/{b}"))
        .unwrap();
    assert!(a.req.grant(&b).unwrap().is_none());
    // Re-issued as built from the live revision, nothing changed.
    let again = h
        .issue_grant(
            &a_id,
            &GrantSpec {
                base_grant_id: Some(first.grant_id.clone()),
                base_revision: Some(first.revision),
                ..auto_spec()
            },
        )
        .await
        .unwrap();
    assert_eq!(again.grant_id, first.grant_id);
    assert_eq!(again.revision, 2);
    assert_eq!(again.agents, first.agents);
    a.until("the grant again", |r| {
        r.grant(&b).unwrap().is_some_and(|g| g.revision == 2)
    })
    .await;
    daemon.shutdown().await;
}

/// #392: a re-issue is tied to the grant and revision B was shown, and a
/// new grant to there being none; over anything else it is refused, not
/// applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_re_issue_is_refused_over_a_grant_b_was_not_shown() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("base-rev-b"), scratch("base-rev-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let on = |g: &batonly_core::grant::Grant| GrantSpec {
        base_grant_id: Some(g.grant_id.clone()),
        base_revision: Some(g.revision),
        ..auto_spec()
    };
    let new = || GrantSpec {
        expect_new: true,
        ..auto_spec()
    };
    // Tied to nothing (neither new nor a base): refused, whatever is live.
    let e = h.issue_grant(&a_id, &auto_spec()).await.unwrap_err();
    assert!(e.to_string().contains("which grant it changes"), "{e}");
    let g1 = h.issue_grant(&a_id, &new()).await.unwrap();
    assert_eq!(g1.revision, 1);
    let e = h.issue_grant(&a_id, &auto_spec()).await.unwrap_err();
    assert!(e.to_string().contains("which grant it changes"), "{e}");
    assert_eq!(h.grant_for(&a_id).unwrap().unwrap(), g1);
    // Half a base (the grant without its revision, or the other way):
    // refused, and nothing changes.
    for half in [
        GrantSpec {
            base_grant_id: Some(g1.grant_id.clone()),
            ..auto_spec()
        },
        GrantSpec {
            base_revision: Some(1),
            ..auto_spec()
        },
    ] {
        let e = h.issue_grant(&a_id, &half).await.unwrap_err();
        assert!(
            e.to_string().contains("both the grant and the revision"),
            "{e}"
        );
    }
    assert_eq!(h.grant_for(&a_id).unwrap().unwrap(), g1);
    // A second "new grant" (queued while the first was): refused, so its
    // defaults never replace what the first set.
    let e = h.issue_grant(&a_id, &new()).await.unwrap_err();
    assert!(
        e.to_string().contains("has a grant now (revision 1)"),
        "{e}"
    );
    let g1r2 = h.issue_grant(&a_id, &on(&g1)).await.unwrap();
    assert_eq!(
        (g1r2.grant_id.clone(), g1r2.revision),
        (g1.grant_id.clone(), 2)
    );
    // Built from revision 1, but 2 is live now.
    let e = h.issue_grant(&a_id, &on(&g1)).await.unwrap_err();
    assert!(e.to_string().contains("now revision 2, not 1"), "{e}");
    // Revoked: a re-issue of it is refused.
    h.revoke_grant(&a_id, "").await.unwrap();
    let e = h.issue_grant(&a_id, &on(&g1r2)).await.unwrap_err();
    assert!(e.to_string().contains("no longer live"), "{e}");
    // Revoked and granted anew (G2 r1), then G1 r1's re-issue runs: the
    // same revision number, another grant: refused.
    let g2 = h.issue_grant(&a_id, &new()).await.unwrap();
    assert_ne!(g2.grant_id, g1.grant_id);
    assert_eq!(g2.revision, 1);
    let e = h.issue_grant(&a_id, &on(&g1)).await.unwrap_err();
    assert!(e.to_string().contains("replaced by another"), "{e}");
    let live = h.grant_for(&a_id).unwrap().unwrap();
    assert_eq!((live.grant_id, live.revision), (g2.grant_id, 1));
    daemon.shutdown().await;
}

/// #444: a re-issue that would drop an agent's `plain_chat` (queued by a
/// CLI from before #444) is refused and the grant stays as it is; one that
/// carries it is issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_re_issue_that_drops_plain_chat_is_refused() {
    use batonly_core::grant::SkillPolicy;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("plain-drop-b"), scratch("plain-drop-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let g1 = h
        .issue_grant(
            &a_id,
            &GrantSpec {
                expect_new: true,
                plain_chat: Some(SkillPolicy::Never),
                default_skill_policy: SkillPolicy::Ask,
                ..auto_spec()
            },
        )
        .await
        .unwrap();
    assert_eq!(g1.agents[0].plain_chat, Some(SkillPolicy::Never));
    let on = |spec: GrantSpec| GrantSpec {
        base_grant_id: Some(g1.grant_id.clone()),
        base_revision: Some(g1.revision),
        ..spec
    };
    let e = h.issue_grant(&a_id, &on(auto_spec())).await.unwrap_err();
    assert!(
        e.to_string()
            .contains("update the batonly CLI and run again"),
        "{e}"
    );
    assert_eq!(h.grant_for(&a_id).unwrap().unwrap(), g1);
    let g2 = h
        .issue_grant(
            &a_id,
            &on(GrantSpec {
                plain_chat: Some(SkillPolicy::Never),
                ..auto_spec()
            }),
        )
        .await
        .unwrap();
    assert_eq!(g2.revision, 2);
    assert_eq!(g2.agents[0].plain_chat, Some(SkillPolicy::Never));
    daemon.shutdown().await;
}

/// The default grant with the agent's one skill `auto`: a listed skill B
/// does not name is `ask` (#391), and these tests run tasks without B's
/// approval.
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

// ---------- B's own key change: the key plumbing (#279 PR 1) ----------

/// Write the wrapper-state row of a key change of B's own into the stopped
/// connector's wire store.
fn set_rotation_row(b_dir: &Path, row: &str) {
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(b_dir).join("wire.sqlite"),
    )
    .unwrap();
    wire.set_meta(batonly_connector::daemon::rotation_marks::META_KEY, row)
        .unwrap();
}

/// S-17 (plan § 2.3 3c, mutation 20): a start with `serving_stopped` set
/// ends every open task `provider_key_rotated` before the reconciliation
/// would reattach it, and starts nothing. A new task from A is refused
/// `provider_rotating`. Without the row the same restart reattaches (see
/// `a_connector_restart_mid_task_reattaches_when_the_runtime_kept_it`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_serving_stopped_ends_open_tasks_before_reconciling_them() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-stop-b"), scratch("rot-stop-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    // The runtime keeps the task: without the stop it would be reattached.
    fake.set_restart_behaviour(RestartBehaviour::Keep);
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "A long one");
    a.until("WORKING", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Working))
    })
    .await;
    daemon.kill().await;
    fake.restart(0);
    set_rotation_row(&b_dir, r#"{"serving_stopped":true,"journal":[]}"#);

    let daemon = start_b(&b_dir, &fake).await;
    let report = daemon.handle().last_reconcile().unwrap();
    assert_eq!(report.paused_canceled.len(), 1, "{report:?}");
    assert!(report.reattached.is_empty(), "{report:?}");
    assert!(report.interrupted.is_empty(), "{report:?}");
    assert_eq!(canceled_reasons(&daemon.handle()), ["provider_key_rotated"]);
    a.until("the task's end", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Canceled))
    })
    .await;
    let view = a.req.store().task(&local).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("provider_key_rotated"));

    // Nothing new is admitted, and nothing reaches the runtime.
    let again = send(&mut a, &b, "Another");
    a.until("REJECTED", |r| {
        r.store()
            .task(&again)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Rejected))
    })
    .await;
    let view = a.req.store().task(&again).unwrap().unwrap();
    assert_eq!(view.reason.as_deref(), Some("provider_rotating"));
    assert_eq!(fake.submissions().len(), 1, "only the first task ever ran");
    daemon.shutdown().await;
}

/// S-17: a request committed (and acked) before the stop but not acted on is
/// replayed at the next start, and with `serving_stopped` set it admits
/// nothing: the task is refused and the runtime never sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_payload_admits_nothing_while_serving_is_stopped() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-replay-b"), scratch("rot-replay-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;

    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let local = send(&mut a, &b, "Never run");
    a.req.flush(&mut a.client).await.unwrap();
    poll_until("the request committed", Duration::from_millis(20), || {
        !daemon.handle().wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    daemon.kill().await;
    set_rotation_row(&b_dir, r#"{"serving_stopped":true}"#);

    let daemon = start_b(&b_dir, &fake).await;
    a.until("REJECTED", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.state == Some(TaskState::Rejected))
    })
    .await;
    assert_eq!(
        a.req
            .store()
            .task(&local)
            .unwrap()
            .unwrap()
            .reason
            .as_deref(),
        Some("provider_rotating")
    );
    assert!(fake.submissions().is_empty());
    assert_eq!(rejected_reasons(&daemon.handle()), ["provider_rotating"]);
    daemon.shutdown().await;
}

/// No row: nothing is stopped and the start is the same as ever.
/// A row that cannot be read refuses the start (fail closed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_key_change_row_refuses_the_start() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-bad-b"), scratch("rot-bad-a"));
    let (_b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // Start and stop once, so the stores exist.
    start_b(&b_dir, &fake).await.shutdown().await;
    set_rotation_row(&b_dir, "this is not a record");
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    let e = Daemon::start(o).unwrap_err().to_string();
    assert!(e.contains("not starting"), "{e}");
}

/// S-15 (R2-1, mutation 19): with the old ID's session closed and the key
/// change not promoted, the relay loop makes no connection, at start or
/// later; the moment the mark is gone it connects. A key change pending
/// without the mark changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_relay_loop_never_signs_in_as_the_old_id_once_its_session_is_closed() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-sess-b"), scratch("rot-sess-a"));
    let (_b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    start_b(&b_dir, &fake).await.shutdown().await;
    // A key change begun on B's key store (sent, as in steps 4 and 5).
    let ks = DataDir::new(&b_dir).key_store().unwrap();
    let now = common::test_now().plus_seconds(5);
    let p = batonly_core::crypto::DeviceIdentity::begin_rotation(&ks, now, now).unwrap();
    batonly_core::crypto::DeviceIdentity::mark_rotation_sent(&ks, &p.new_id()).unwrap();

    // Steps 4 and 5 (no mark): the old ID signs in, as before.
    let daemon = start_b(&b_dir, &fake).await;
    daemon.shutdown().await;
    // Closed for good: no connection at start.
    set_rotation_row(&b_dir, r#"{"old_session_closed":true}"#);
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await);
    assert!(
        !daemon.wait_connected(Duration::from_secs(4)).await,
        "signed in as the old ID after its session was closed"
    );
    // The mark cleared: the loop looks again and connects.
    set_rotation_row(&b_dir, r#"{"old_session_closed":false}"#);
    assert!(daemon.wait_connected(T).await);
    daemon.shutdown().await;
}

/// The key plumbing: the sealer's key, the sealer's ring and the shared
/// signing key are one identity. Replacing it is seen by all at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_key_holder_switches_with_the_shared_identity() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-handle-b"), scratch("rot-handle-a"));
    let (b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    assert_eq!(daemon.handle().device_id(), b);
    let next = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
    let next_id = next.device.device_id();
    daemon.handle().replace_identity_for_test(next);
    assert_eq!(daemon.handle().device_id(), next_id);
    daemon.shutdown().await;
}

/// R929-2: the stream transport the daemon itself builds (in the relay
/// loop, from the relay's `hello`) takes its key from the shared handle
/// and asks the sign-in guard: with the old ID's session closed it makes no
/// connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stream_transport_the_daemon_builds_asks_the_sign_in_guard() {
    use batonly_connector::mode3::AttemptName;
    use batonly_connector::mode3::relay_transport::StreamTunnel;
    use batonly_connector::mode3::tunnel::TunnelTransport as _;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-stream-b"), scratch("rot-stream-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut transport = None;
    poll_until("the stream transport", Duration::from_millis(50), || {
        transport = h.stream_transport_for_test();
        transport.is_some()
    })
    .await;
    let transport = transport.unwrap();
    let attempt = AttemptName::new("019a7a3e-7400-7000-8000-0000000000f3").unwrap();
    transport.register(
        attempt.clone(),
        StreamTunnel {
            tunnel_id: "019a7a3e-7400-7000-8000-0000000000f3".parse().unwrap(),
            stream_secret: batonly_core::mode3::StreamSecret::from_bytes([3; 32]),
            peer: a_id,
        },
    );
    // A key change begun on the running connector's key store, and the old
    // ID's session closed.
    let ks = DataDir::new(&b_dir).key_store().unwrap();
    let now = common::test_now().plus_seconds(5);
    batonly_core::crypto::DeviceIdentity::begin_rotation(&ks, now, now).unwrap();
    set_rotation_row(&b_dir, r#"{"old_session_closed":true}"#);
    let Err(e) = tokio::time::timeout(Duration::from_secs(10), transport.connect(&attempt, 0))
        .await
        .expect("a stream connection was tried")
    else {
        panic!("connected");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    daemon.shutdown().await;
}

/// R929-11: the guard the daemon installs compares the key store's ID with
/// the key the shared handle holds now. With the old ID's session marked
/// closed and no key change pending, the key the store holds may sign in; a
/// handle that holds another key (the old process after a promotion) may not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemons_guard_compares_the_key_the_handle_holds() {
    use batonly_connector::mode3::AttemptName;
    use batonly_connector::mode3::relay_transport::StreamTunnel;
    use batonly_connector::mode3::tunnel::TunnelTransport as _;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-held-b"), scratch("rot-held-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let mut transport = None;
    poll_until("the stream transport", Duration::from_millis(50), || {
        transport = h.stream_transport_for_test();
        transport.is_some()
    })
    .await;
    let transport = transport.unwrap();
    let attempt = AttemptName::new("019a7a3e-7400-7000-8000-0000000000f4").unwrap();
    transport.register(
        attempt.clone(),
        StreamTunnel {
            tunnel_id: "019a7a3e-7400-7000-8000-0000000000f4".parse().unwrap(),
            stream_secret: batonly_core::mode3::StreamSecret::from_bytes([4; 32]),
            peer: a_id,
        },
    );
    // Marked closed, nothing pending: the key the store holds signs in (the
    // attempt goes on to dial, and may fail or wait for other reasons).
    set_rotation_row(&b_dir, r#"{"old_session_closed":true}"#);
    match tokio::time::timeout(Duration::from_secs(3), transport.connect(&attempt, 0)).await {
        Err(_) => {}
        Ok(r) => assert!(
            r.err()
                .is_none_or(|e| e.kind() != std::io::ErrorKind::PermissionDenied),
            "refused although the key is the store's"
        ),
    }
    // The process now holds a key the store does not have: refused.
    h.replace_identity_for_test(
        batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap(),
    );
    let Err(e) = tokio::time::timeout(Duration::from_secs(10), transport.connect(&attempt, 1))
        .await
        .expect("a stream connection was tried")
    else {
        panic!("connected");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    daemon.shutdown().await;
}

/// R929-2: both proxy wrappers the daemon builds (Mode 2's, and the metered
/// Mode 1 one) sign with the shared identity handle, so they follow a
/// replaced identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_proxy_wrappers_the_daemon_builds_follow_the_shared_identity() {
    watchdog();
    let relay = Relay::start().await;
    for mode1 in [false, true] {
        let name = if mode1 { "rot-p1" } else { "rot-p2" };
        let (b_dir, a_dir) = (scratch(&format!("{name}-b")), scratch(&format!("{name}-a")));
        let (b, _a) = pair(&relay, &b_dir, &a_dir).await;
        let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
        let proxy = batonly_proxy::Proxy::bind(batonly_proxy::ProxyConfig::default())
            .await
            .unwrap();
        let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
        o.tick = Duration::from_millis(100);
        o.orchestrator.ready_poll = Duration::from_millis(10);
        let settings = batonly_connector::mode2::Mode2Settings::default();
        if mode1 {
            o.mode1_proxy = Some((
                proxy.into(),
                settings,
                batonly_connector::policy::Mode1Caps::default(),
            ));
        } else {
            o.mode2_proxy = Some((proxy.into(), settings));
        }
        let daemon = Daemon::start(o).unwrap();
        assert!(daemon.wait_ready(T).await);
        let h = daemon.handle();
        let wrapper = h.copy_proxy().expect("the daemon built a proxy wrapper");
        assert!(wrapper.signer_device_id() == b, "{name}: starts as B");
        let next = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
        let next_id = next.device.device_id();
        h.replace_identity_for_test(next);
        assert!(
            wrapper.signer_device_id() == next_id,
            "{name}: the wrapper kept a copy of the key"
        );
        daemon.shutdown().await;
    }
}

/// `EXIT_ROTATED`: the daemon's request to exit for a key change ends the
/// run as `Rotated` (the process then exits non-zero); a plain stop is
/// `Stopped`, and nothing asks for the former without a key change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_to_exit_for_a_key_change_ends_the_run_rotated() {
    use batonly_connector::daemon::{EXIT_ROTATED, Ended, wait_for_end};
    watchdog();
    assert_ne!(
        EXIT_ROTATED, 0,
        "a service manager restarts on failure only"
    );
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("rot-exit-b"), scratch("rot-exit-a"));
    let (_b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let stopped = wait_for_end(&daemon, tokio::time::sleep(Duration::from_millis(200))).await;
    assert_eq!(stopped, Ended::Stopped);
    daemon.handle().exit_for_rotation();
    let rotated = wait_for_end(&daemon, std::future::pending()).await;
    assert_eq!(rotated, Ended::Rotated);
    daemon.shutdown().await;
}

// ---------- the own-device mark (Mode 3A) ----------

use batonly_connector::daemon::own_device::{Confirmed, Refusal, Shown};

/// The wire meta key of B's user's confirmation of `peer`'s mark.
fn confirmed_row(peer: &DeviceId) -> String {
    format!("own_device_confirmed/{peer}")
}

/// The wire meta key of why `peer`'s mark was cleared, for `pair list`.
fn cleared_by_row(peer: &DeviceId) -> String {
    format!("own_device_cleared_by/{peer}")
}

/// B's user's confirmation of `peer`'s mark, as the store has it.
fn confirmation(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> Option<Confirmed> {
    h.wire()
        .meta(&confirmed_row(peer))
        .unwrap()
        .map(|v| serde_json::from_str(&v).unwrap())
}

/// Mark B's record of `peer` in its file only, as something other than
/// the confirmation could.
fn mark_in_file(b_dir: &Path, peer: &DeviceId) {
    let dd = DataDir::new(b_dir);
    let mut stored = dd.load_peer(peer).unwrap().unwrap();
    stored.record.own_device = true;
    dd.save_peer(&stored).unwrap();
}

/// A mark counts only with B's user's confirmation in the connector's
/// store, written by the confirmation's command for the current pin. A
/// record marked in its file by anything else (by hand, or a backup
/// restored after the mark was withdrawn) is not held, from the start or
/// at the next reload, and is saved without the mark. A confirmation for
/// an earlier pin holds nothing. A restart keeps the hold only with the
/// confirmation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mark_is_held_only_with_its_confirmation_in_the_store() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-confirm-b"), scratch("own-confirm-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));

    // Marked in the file before the connector starts: not held from the
    // start, and saved without the mark.
    mark_in_file(&b_dir, &a_id);
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    let h = daemon.handle();
    assert!(!h.holds_own_device(&a_id), "not held at start");
    assert!(
        !b_record(&b_dir, &a_id).own_device,
        "saved without the mark"
    );
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);

    // Marked in the file while the connector runs: the same.
    mark_in_file(&b_dir, &a_id);
    h.reload_peers();
    assert!(!h.holds_own_device(&a_id));
    assert!(!b_record(&b_dir, &a_id).own_device);
    assert_eq!(confirmation(&h, &a_id), None);

    // Through the confirmation's command: the confirmation is written for
    // this pin, and the pair is held.
    let seen = shown(&b_dir, &a_id);
    let v = queued(
        &b_dir,
        json!({"op": "peer.own.set", "peer": a_id, "shown": seen}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    let c = confirmation(&h, &a_id).expect("the confirmation");
    let rec = b_record(&b_dir, &a_id);
    assert_eq!(
        (c.paired_at, c.verified_at, c.kid.as_str()),
        (rec.paired_at, rec.verified_at(), rec.enc_key.kid.as_str())
    );
    assert!(rec.own_device && h.holds_own_device(&a_id));

    // A copy of the marked file, restored after B's user withdrew the
    // mark: not held, and saved without the mark.
    let path = b_dir.join("peers").join(format!("{a_id}.json"));
    let marked_file = std::fs::read(&path).unwrap();
    let v = queued(&b_dir, json!({"op": "peer.own.clear", "peer": a_id})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(confirmation(&h, &a_id), None, "the clear deletes it");
    std::fs::write(&path, &marked_file).unwrap();
    h.reload_peers();
    assert!(!h.holds_own_device(&a_id));
    assert!(!b_record(&b_dir, &a_id).own_device);

    // A confirmation for an earlier pin (the two paired again) holds
    // nothing, and goes.
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&a_id));
    rewrite_record(&h, &b_dir, &a_id, |r| {
        r.paired_at = r.paired_at.plus_seconds(1);
    });
    assert!(!h.holds_own_device(&a_id));
    assert!(!b_record(&b_dir, &a_id).own_device);
    assert_eq!(confirmation(&h, &a_id), None);

    // A restart keeps the hold with the confirmation.
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    daemon.shutdown().await;
    let daemon = start_b(&b_dir, &fake).await;
    assert!(daemon.handle().holds_own_device(&a_id));
    daemon.shutdown().await;
    // And not without it.
    batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap()
    .delete_meta(&confirmed_row(&a_id))
    .unwrap();
    let daemon = start_b(&b_dir, &fake).await;
    assert!(!daemon.handle().holds_own_device(&a_id));
    assert!(!b_record(&b_dir, &a_id).own_device);
    daemon.shutdown().await;
}

/// B's record of `peer`, as its file has it.
fn b_record(b_dir: &Path, peer: &DeviceId) -> batonly_core::pairing::PeerRecord {
    DataDir::new(b_dir).load_peer(peer).unwrap().unwrap().record
}

/// What a confirmation for B's record of `peer` shows.
fn shown(b_dir: &Path, peer: &DeviceId) -> Shown {
    Shown::of(&b_record(b_dir, peer))
}

/// The text of B's file for `peer`.
fn peer_file(b_dir: &Path, peer: &DeviceId) -> String {
    std::fs::read_to_string(b_dir.join("peers").join(format!("{peer}.json"))).unwrap()
}

/// Write B's record of a peer, changed by `change`, and have the connector
/// read it.
fn rewrite_record(
    h: &batonly_connector::daemon::DaemonHandle,
    b_dir: &Path,
    peer: &DeviceId,
    change: impl FnOnce(&mut batonly_core::pairing::PeerRecord),
) {
    let dd = DataDir::new(b_dir);
    let mut stored = dd.load_peer(peer).unwrap().unwrap();
    change(&mut stored.record);
    dd.save_peer(&stored).unwrap();
    h.reload_peers();
}

/// How many `card.update`s B's connector has sealed for `peer`.
fn card_updates(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> usize {
    h.wire()
        .sent_kinds(peer)
        .unwrap()
        .iter()
        .filter(|k| *k == "card.update")
        .count()
}

/// Run a command through the connector's queue and return its answer.
async fn queued(b_dir: &Path, body: Value) -> Value {
    match submit_command(b_dir, &body, T).await.unwrap() {
        CommandOutcome::Done(v) => refusal_shape(v),
        CommandOutcome::Queued(st) => panic!("the daemon did not run the command: {st:?}"),
    }
}

/// Only B's user marks a pair, through the confirmation's command, and
/// only a pair B treats as verified with the version 2 code whose record
/// is the one the confirmation showed. Pairing leaves the pair unmarked.
/// A pair is held only while all of that is still true: a marked record
/// that is unverified, verified with the old code, unreadable, or whose
/// key can't be used is not held, and can't be marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_bs_user_marks_a_pair_and_only_a_verified_version_2_one() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-set-b"), scratch("own-set-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    // Pairing never sets the mark, and writes no such member.
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    assert!(!peer_file(&a_dir, &b).contains("own_device"));
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert!(!h.holds_own_device(&a_id));

    // A confirmation shown for another record marks nothing.
    let seen = shown(&b_dir, &a_id);
    let other = Shown {
        verified_at: seen.verified_at.plus_seconds(1),
        ..seen
    };
    assert_eq!(h.set_own_device(&a_id, &other).await, Err(Refusal::Changed));
    assert!(!b_record(&b_dir, &a_id).own_device && !h.holds_own_device(&a_id));

    assert_eq!(h.set_own_device(&a_id, &seen).await, Ok(false));
    assert!(b_record(&b_dir, &a_id).own_device && h.holds_own_device(&a_id));
    assert_eq!(h.set_own_device(&a_id, &seen).await, Ok(true), "already");

    // Through the queue, as `batonly pair own` does: withdrawn, refused
    // without a confirmation, set with one.
    let v = queued(&b_dir, json!({"op": "peer.own.clear", "peer": a_id})).await;
    assert_eq!(
        (&v["ok"], &v["was_marked"]),
        (&json!(true), &json!(true)),
        "{v}"
    );
    assert!(!h.holds_own_device(&a_id));
    assert!(
        !peer_file(&b_dir, &a_id).contains("own_device"),
        "false is not written"
    );
    let v = queued(&b_dir, json!({"op": "peer.own.set", "peer": a_id})).await;
    assert_eq!(
        (&v["ok"], &v["reason"]),
        (&json!(false), &json!("own_device_no_confirmation"))
    );
    let v = queued(
        &b_dir,
        json!({"op": "peer.own.set", "peer": a_id, "shown": other}),
    )
    .await;
    assert_eq!(
        (&v["ok"], &v["reason"]),
        (&json!(false), &json!("own_device_pair_changed"))
    );
    assert!(!h.holds_own_device(&a_id) && !b_record(&b_dir, &a_id).own_device);
    let v = queued(
        &b_dir,
        json!({"op": "peer.own.set", "peer": a_id, "shown": seen}),
    )
    .await;
    assert_eq!(
        (&v["ok"], &v["already"]),
        (&json!(true), &json!(false)),
        "{v}"
    );
    assert!(h.holds_own_device(&a_id));

    // Verified with the old code: the mark in the record has no effect,
    // and such a pair can't be marked.
    rewrite_record(&h, &b_dir, &a_id, |r| r.safety_code_version = 1);
    assert!(b_record(&b_dir, &a_id).own_device && !h.holds_own_device(&a_id));
    let seen = shown(&b_dir, &a_id);
    assert_eq!(h.set_own_device(&a_id, &seen).await, Err(Refusal::OldCode));

    // Unverified.
    rewrite_record(&h, &b_dir, &a_id, |r| {
        r.safety_code_version = 2;
        r.safety_code_verified = false;
    });
    assert!(b_record(&b_dir, &a_id).own_device && !h.holds_own_device(&a_id));
    assert_eq!(
        h.set_own_device(&a_id, &seen).await,
        Err(Refusal::Unverified)
    );

    // Verified again: the mark in the record counts again.
    rewrite_record(&h, &b_dir, &a_id, |r| r.safety_code_verified = true);
    assert!(h.holds_own_device(&a_id));

    // A record that can't be read: not held, and nothing is marked.
    let path = b_dir.join("peers").join(format!("{a_id}.json"));
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    h.reload_peers();
    assert!(!h.holds_own_device(&a_id));
    assert!(matches!(
        h.set_own_device(&a_id, &seen).await,
        Err(Refusal::Unreadable(_))
    ));
    std::fs::write(&path, &good).unwrap();
    h.reload_peers();
    assert!(h.holds_own_device(&a_id));

    // A pinned key that can't be used.
    let (a_key, _) = a_keys(&a_dir, &b);
    rewrite_record(&h, &b_dir, &a_id, |r| {
        r.enc_key =
            batonly_core::crypto::EncKeyStatement::sign(&a_key, &[0u8; 32], Timestamp::now());
    });
    assert!(b_record(&b_dir, &a_id).own_device && !h.holds_own_device(&a_id));
    assert_eq!(
        h.set_own_device(&a_id, &seen).await,
        Err(Refusal::KeyUnusable)
    );
    daemon.shutdown().await;
}

/// One re-verification that A starts and B's user accepts: B's user
/// answers `b_matched` on the words shown, then A's user that they match.
async fn reverify_round(
    a: &mut A,
    h: &batonly_connector::daemon::DaemonHandle,
    b: &DeviceId,
    a_id: &DeviceId,
    b_matched: bool,
) {
    a.req.reverify_start(b).unwrap();
    let prompt = a_until_b_view(a, h, a_id, "the request", |v| v.stage == Stage::Prompt).await;
    let session: Uuid7 = prompt.session.parse().unwrap();
    h.reverify_respond(a_id, &session, true).unwrap();
    let shown = a_until_b_view(a, h, a_id, "the words", |v| {
        v.session == session.as_str() && matches!(v.stage, Stage::Compare { .. })
    })
    .await;
    let Stage::Compare { words, .. } = shown.stage else {
        unreachable!()
    };
    let _ = h
        .reverify_decide(a_id, &session, b_matched, &words)
        .await
        .unwrap();
    a.until("A shows the words", |r| a_words_in(r, b)).await;
    {
        let s = a.req.reverify_view(b).unwrap().session;
        a.req.reverify_decide(b, &s, true).unwrap();
    }
    a.until("the result sent", |_| true).await;
}

/// B's user answers *Doesn't match*: the pair is flagged and its
/// own-device mark is cleared, in its record too, and B's user is told. A
/// re-verification that matches afterwards verifies the pair but never
/// sets the mark again: that takes a new confirmation. The cards are sent
/// again each time what they say about the mark changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doesnt_match_clears_the_mark_and_a_later_match_does_not_set_it() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-mismatch-b"), scratch("own-mismatch-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let cards = card_updates(&h, &a_id);
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&a_id));
    assert_eq!(card_updates(&h, &a_id), cards + 1, "sent again when marked");
    let confirmed = confirmation(&h, &a_id).unwrap();

    // A re-verification that matches keeps the hold: the confirmation is
    // for the pin, not for when its words were compared.
    reverify_round(&mut a, &h, &b, &a_id, true).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(rec.verified_at() > confirmed.verified_at, "compared again");
    assert!(rec.own_device && h.holds_own_device(&a_id));
    assert_eq!(confirmation(&h, &a_id), Some(confirmed));
    assert_eq!(card_updates(&h, &a_id), cards + 1);

    reverify_round(&mut a, &h, &b, &a_id, false).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(!rec.safety_code_verified, "flagged");
    assert!(!rec.own_device, "cleared in the record");
    assert_eq!(confirmation(&h, &a_id), None, "and its confirmation");
    // B's user is told in `pair list`.
    assert_eq!(
        h.wire().meta(&cleared_by_row(&a_id)).unwrap().as_deref(),
        Some("doesnt_match")
    );
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    assert!(!h.holds_own_device(&a_id));
    let Stage::Done { message, .. } = h.reverify_view(&a_id).unwrap().stage else {
        panic!("ended")
    };
    assert!(
        message.contains("was marked as your own device. The mark is taken off"),
        "{message}"
    );
    until_b("the cards sent again without the mark", || {
        card_updates(&h, &a_id) == cards + 2
    })
    .await;

    // A match verifies the pair again, and leaves it unmarked.
    reverify_round(&mut a, &h, &b, &a_id, true).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(rec.safety_code_verified);
    assert!(!rec.own_device && !h.holds_own_device(&a_id));
    // Nothing about the mark changed: no cards.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(card_updates(&h, &a_id), cards + 2);
    // B's user marks it again, with a new confirmation, and is no longer
    // told that it was cleared.
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&a_id));
    assert_eq!(h.wire().meta(&cleared_by_row(&a_id)).unwrap(), None);
    daemon.shutdown().await;
}

/// A check that did not finish on B (the peer can cause one) flags the
/// pair: the mark stays in the record, without effect, and counts again
/// once a re-verification matches, with no new confirmation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_incomplete_check_leaves_the_mark_in_the_record_without_effect() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-incomplete-b"), scratch("own-incomplete-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    let mut a = A::open(&a_dir).await;
    a.req.reverify_start(&b).unwrap();
    let asked = a_until_b_view(&mut a, &h, &a_id, "the request", |v| {
        v.stage == Stage::Prompt
    })
    .await;
    // A stops reading before B answers, so no reveal comes; the connector
    // stops with its nonce out.
    let session: Uuid7 = asked.session.parse().unwrap();
    h.reverify_respond(&a_id, &session, true).unwrap();
    daemon.kill().await;

    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let rec = b_record(&b_dir, &a_id);
    assert!(!rec.safety_code_verified, "flagged");
    assert!(rec.own_device, "the mark stays in the record");
    assert!(!h.holds_own_device(&a_id), "and has no effect");
    a.until("A told", |r| {
        r.reverify_view(&b)
            .is_some_and(|v| matches!(v.stage, batonly_client::model::ReverifyStage::Done { .. }))
    })
    .await;

    // A re-verification that matches.
    reverify_round(&mut a, &h, &b, &a_id, true).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(rec.safety_code_verified && rec.own_device);
    assert!(h.holds_own_device(&a_id));

    // The peer's user answers that the words don't match, B's user that
    // they do: the peer's answer clears no mark, and B is shown the peer's
    // report. A "no" from either side ends that check as failed (C49,
    // Steerer's ruling on #1665): B's *Match* verifies nothing, so the mark
    // stays in the record without effect.
    a.req.reverify_start(&b).unwrap();
    let prompt = a_until_b_view(&mut a, &h, &a_id, "the request", |v| {
        v.stage == Stage::Prompt
    })
    .await;
    let session: Uuid7 = prompt.session.parse().unwrap();
    h.reverify_respond(&a_id, &session, true).unwrap();
    let shown = a_until_b_view(&mut a, &h, &a_id, "the words", |v| {
        v.session == session.as_str() && matches!(v.stage, Stage::Compare { .. })
    })
    .await;
    let Stage::Compare { words, .. } = shown.stage else {
        unreachable!()
    };
    a.until("A shows the words", |r| a_words_in(r, &b)).await;
    {
        let on_a = a.req.reverify_view(&b).unwrap().session;
        a.req.reverify_decide(&b, &on_a, false).unwrap();
    }
    a_until_b_view(&mut a, &h, &a_id, "the peer's report", |v| {
        v.peer_warning.is_some()
    })
    .await;
    assert!(
        b_record(&b_dir, &a_id).own_device,
        "the peer's answer clears nothing"
    );
    let _ = h
        .reverify_decide(&a_id, &session, true, &words)
        .await
        .unwrap();
    let rec = b_record(&b_dir, &a_id);
    assert!(!rec.safety_code_verified && rec.own_device);
    assert!(!h.holds_own_device(&a_id));
    daemon.shutdown().await;
}

/// Makes a folder writable again however the test ends.
#[cfg(unix)]
struct WritableAgain(std::path::PathBuf);

#[cfg(unix)]
impl Drop for WritableAgain {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// B's user answers *Doesn't match* while the pair's record can't be
/// saved (its folder is read-only). The mark is cleared all the same: a
/// note in the connector's store holds the pair unmarked, after a restart
/// too, although the file still has the mark; once the file can be
/// written the connector saves it without the mark; and a re-verification
/// that matches does not bring it back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mark_cleared_while_the_record_cant_be_saved_stays_cleared_after_a_restart() {
    use std::os::unix::fs::PermissionsExt as _;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-unsaved-b"), scratch("own-unsaved-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    let mut a = A::open(&a_dir).await;

    let peers = DataDir::new(&b_dir).peers_dir().unwrap();
    let writable = WritableAgain(peers.clone());
    std::fs::set_permissions(&peers, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(peers.join("probe"), b"").is_ok() {
        // Permissions don't bind this user (root): nothing to test.
        let _ = std::fs::remove_file(peers.join("probe"));
        drop(writable);
        daemon.shutdown().await;
        return;
    }
    let note = format!("own_device_cleared/{a_id}");

    reverify_round(&mut a, &h, &b, &a_id, false).await;
    assert!(
        b_record(&b_dir, &a_id).own_device,
        "the file could not be saved"
    );
    assert!(!h.holds_own_device(&a_id), "cleared all the same");
    assert!(
        h.wire().meta(&note).unwrap().is_some(),
        "noted in the store"
    );
    daemon.kill().await;

    // After a restart the file still says marked (and verified: the flag
    // could not be saved either). The note keeps the pair unmarked, from
    // the moment the connector starts: it is read before anything runs,
    // not only by the first tick.
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    let h = daemon.handle();
    assert!(!h.holds_own_device(&a_id), "not held at start");
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    let rec = b_record(&b_dir, &a_id);
    assert!(rec.own_device && rec.safety_code_verified);
    assert!(!h.holds_own_device(&a_id));
    let ticks = h.passes();
    until_b("a few ticks", || h.passes() >= ticks + 3).await;
    assert!(!h.holds_own_device(&a_id));
    assert!(h.wire().meta(&note).unwrap().is_some());

    // The folder is writable again: the record is saved without the mark,
    // and the note goes.
    drop(writable);
    until_b("the record saved without the mark", || {
        !b_record(&b_dir, &a_id).own_device && h.wire().meta(&note).unwrap().is_none()
    })
    .await;
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    assert!(!h.holds_own_device(&a_id));
    // A re-verification that matches does not bring the mark back.
    reverify_round(&mut a, &h, &b, &a_id, true).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(rec.safety_code_verified && !rec.own_device);
    assert!(!h.holds_own_device(&a_id));
    // Marking it again takes a new confirmation, and works.
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&a_id));
    daemon.shutdown().await;
}

/// B accepts a device key rotation for a marked pair: the mark is not
/// carried to the new key. The new pin is unmarked, re-verifying it does
/// not mark it, and B's user marks it again with a new confirmation. A
/// rotation to a key that is already paired, and marked, clears that
/// pair's mark too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_key_rotation_clears_the_mark() {
    use batonly_core::crypto::DeviceKey;
    use batonly_core::pairing::Rotation;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, a2_dir, new_dir) = (
        scratch("own-rotate-b"),
        scratch("own-rotate-a"),
        scratch("own-rotate-a2"),
        scratch("own-rotate-new"),
    );
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, a2_id) = pair(&relay, &b_dir, &a2_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_sharing(&b_dir, &fake, true).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    for id in [&a_id, &a2_id] {
        assert_eq!(h.set_own_device(id, &shown(&b_dir, id)).await, Ok(false));
        assert!(h.holds_own_device(id));
    }

    // A rotates to a new key.
    let (new_ident, _) = DataDir::new(&new_dir).identity(Timestamp::now()).unwrap();
    let new_key = DeviceKey::from_seed(&new_ident.device.seed());
    let new_id = new_key.device_id();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let at = Timestamp::now();
    let r = Rotation::sign(&a_key, &new_key, new_ident.enc_keys.current_statement(), at).unwrap();
    let env = seal_to(
        &a_key,
        &b,
        &b_enc,
        10_000,
        "identity.update",
        json!({ "rotate": r }),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b("the old key forgotten", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    until_b("the new key pinned", || {
        DataDir::new(&b_dir).load_peer(&new_id).unwrap().is_some()
    })
    .await;
    let pinned = b_record(&b_dir, &new_id);
    assert!(!pinned.safety_code_verified);
    assert!(!pinned.own_device, "the new key starts unmarked");
    // The old key's confirmation goes with it (just after its file); the
    // new key has none, and B's user is told the key change cleared the
    // mark.
    until_b("the old key's confirmation gone", || {
        confirmation(&h, &a_id).is_none()
    })
    .await;
    assert_eq!(confirmation(&h, &new_id), None);
    assert_eq!(
        h.wire().meta(&cleared_by_row(&new_id)).unwrap().as_deref(),
        Some("key_change")
    );
    assert!(!peer_file(&b_dir, &new_id).contains("own_device"));
    assert!(!h.holds_own_device(&a_id) && !h.holds_own_device(&new_id));
    // Not while its re-check is owed.
    assert_eq!(
        h.set_own_device(&new_id, &shown(&b_dir, &new_id)).await,
        Err(Refusal::Unverified)
    );

    // The re-check matches: verified, and still unmarked.
    common::reverify_rotated(&h, &b_dir, new_ident, &relay.url(), 0)
        .await
        .unwrap();
    let pinned = b_record(&b_dir, &new_id);
    assert!(pinned.safety_code_verified);
    assert!(!pinned.own_device && !h.holds_own_device(&new_id));
    assert_eq!(
        h.set_own_device(&new_id, &shown(&b_dir, &new_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&new_id));
    assert_eq!(h.wire().meta(&cleared_by_row(&new_id)).unwrap(), None);

    // The new key now rotates to A2's key, which B has paired and marked:
    // the old key is forgotten, and A2's pair is unmarked (its
    // verification is its own and stays).
    let (a2_ident, _) = DataDir::new(&a2_dir).identity(Timestamp::now()).unwrap();
    let a2_key = DeviceKey::from_seed(&a2_ident.device.seed());
    let at = Timestamp::now();
    let r = Rotation::sign(&new_key, &a2_key, a2_ident.enc_keys.current_statement(), at).unwrap();
    let env = seal_to(
        &new_key,
        &b,
        &b_enc,
        20_000,
        "identity.update",
        json!({ "rotate": r }),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b("the rotated key forgotten", || {
        DataDir::new(&b_dir).load_peer(&new_id).unwrap().is_none()
    })
    .await;
    let a2 = b_record(&b_dir, &a2_id);
    assert!(a2.safety_code_verified);
    assert!(!a2.own_device && !h.holds_own_device(&a2_id));
    assert_eq!(confirmation(&h, &a2_id), None);
    until_b("the rotated key's confirmation gone", || {
        confirmation(&h, &new_id).is_none()
    })
    .await;
    assert_eq!(
        h.wire().meta(&cleared_by_row(&a2_id)).unwrap().as_deref(),
        Some("key_change")
    );
    assert!(!h.holds_own_device(&new_id));
    daemon.shutdown().await;
}

/// Unpairing drops the mark with the record, and the same two devices
/// paired again start unmarked: nothing of the earlier record is carried
/// into the new one, whether the pair was removed first or paired over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpairing_drops_the_mark_and_pairing_again_starts_unmarked() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-unpair-b"), scratch("own-unpair-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(h.holds_own_device(&a_id));

    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    until_b("A forgotten", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    assert!(!h.holds_own_device(&a_id));
    assert_eq!(confirmation(&h, &a_id), None, "gone with the pin");
    // Nothing to mark once the pair is gone.
    let gone = Shown {
        paired_at: Timestamp::now(),
        verified_at: Timestamp::now(),
    };
    assert_eq!(
        h.set_own_device(&a_id, &gone).await,
        Err(Refusal::NotPaired)
    );
    daemon.shutdown().await;

    // Paired again: a new record, unmarked.
    pair(&relay, &b_dir, &a_dir).await;
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    assert!(!h.holds_own_device(&a_id));
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    assert!(b_record(&b_dir, &a_id).own_device && h.holds_own_device(&a_id));
    daemon.shutdown().await;

    // Paired over a marked record, with no unpairing in between.
    pair(&relay, &b_dir, &a_dir).await;
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    let daemon = start_b(&b_dir, &fake).await;
    assert!(!daemon.handle().holds_own_device(&a_id));
    daemon.shutdown().await;
}

/// Nothing a peer sends sets the mark: payloads that carry an `own_device`
/// member wherever one could go are acted on or refused as before, and
/// the record stays unmarked, also when one of them makes B rewrite it.
/// A routine encryption key update of a marked pair changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_a_peer_sends_sets_the_mark() {
    use batonly_core::crypto::{EncKeyStatement, EncryptionSecret};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-received-b"), scratch("own-received-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let grant = h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let statement = |after_s: i64| {
        EncKeyStatement::sign(
            &a_key,
            &EncryptionSecret::generate().unwrap().public_key(),
            Timestamp::now().plus_seconds(after_s),
        )
    };
    let id = || {
        batonly_core::envelope::new_envelope_id(Timestamp::now())
            .unwrap()
            .as_str()
            .to_owned()
    };
    let mut inside = statement(2).to_value();
    inside["own_device"] = json!(true);
    let beside = statement(4);
    let mut task = unverified_task_request();
    task["task"] = json!({
        "grant_id": grant.grant_id, "grant_revision": grant.revision, "agent_id": "research",
        "skill_id": "summarise", "mode": 3, "own_device": true,
        "mode3": {"own_device": true},
    });
    task.insert("own_device".into(), json!(true));
    let sent: Vec<(&str, Value)> = vec![
        ("identity.update", json!({"enc_key": inside})),
        // Applied: B rewrites its record of A with the newer key.
        (
            "identity.update",
            json!({"enc_key": beside.to_value(), "own_device": true}),
        ),
        ("identity.update", json!({"own_device": true})),
        ("pair.confirm", json!({"own_device": true})),
        ("pair.accept", json!({"own_device": true, "name": "A"})),
        ("pair.own", json!({"own_device": true, "peer": b})),
        ("peer.own.set", json!({"peer": b, "own_device": true})),
        ("card.list", json!({"own_device": true})),
        (
            "card.update",
            json!({"removed": [], "cards": [{"own_device": true, "capabilities": {"extensions": [
                {"params": {"modes": [{"mode": 3, "own_device": true}]}}]}}]}),
        ),
        (
            "grant.issue",
            json!({"grant": {"own_device": true}, "own_device": true}),
        ),
        (
            "pair.verify.request",
            json!({"session": id(), "initiator_kid": "x", "responder_kid": "y",
                   "commit": "z", "own_device": true}),
        ),
        ("a2a.request", Value::Object(task)),
    ];
    for (n, (kind, body)) in sent.into_iter().enumerate() {
        let env = seal_to(&a_key, &b, &b_enc, 10_000 + n as u64, kind, body);
        // Accepted or refused as an envelope; either way nothing is marked.
        let _ = h.receive_envelope(&env);
    }
    until_b("all acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rec = b_record(&b_dir, &a_id);
    assert!(!rec.own_device);
    assert!(!peer_file(&b_dir, &a_id).contains("own_device"));
    assert!(!h.holds_own_device(&a_id));
    assert_eq!(
        rec.enc_key, beside,
        "the record was rewritten, and stayed unmarked"
    );
    // The Mode 3 task was refused, and nothing ran.
    assert!(fake.submissions().is_empty());

    // A routine encryption key update keeps a mark B's user set.
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    let newer = statement(6);
    let env = seal_to(
        &a_key,
        &b,
        &b_enc,
        11_000,
        "identity.update",
        json!({"enc_key": newer.to_value()}),
    );
    assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted);
    until_b("the key updated", || {
        b_record(&b_dir, &a_id).enc_key == newer
    })
    .await;
    assert!(b_record(&b_dir, &a_id).own_device && h.holds_own_device(&a_id));
    daemon.shutdown().await;
}

/// Withdrawal through the daemon (mode3.md § 14.2): while the pair is
/// held its Mode 3 task is left alone; when B's user withdraws the mark
/// the task ends `CANCELED` with `mode3_not_own_device`, and the cards
/// are sent again. A Mode 3 task of a pair that is not held is ended by
/// the tick. No Mode 3 task can be admitted yet, so the tasks here are
/// Mode 1 tasks changed in the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn withdrawing_the_mark_ends_the_pairs_mode3_tasks() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-withdraw-b"), scratch("own-withdraw-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    let spec = GrantSpec {
        concurrent_tasks: 3,
        ..auto_spec()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );

    let make_mode3 = |h: &batonly_connector::daemon::DaemonHandle| {
        let store = h.orchestrator().store();
        for t in store.open_tasks().unwrap() {
            store
                .update_task(&t.task_id, |t| {
                    t.mode = batonly_core::types::Mode::AHostsExecution;
                    Some(Vec::new())
                })
                .unwrap();
        }
    };
    let working = async |a: &mut A, local: &str| {
        let l = local.to_owned();
        a.until("WORKING", |r| state_is(r, &l, TaskState::Working))
            .await;
    };
    let first = send(&mut a, &b, "Take your time");
    working(&mut a, &first).await;
    make_mode3(&h);
    // Held: several ticks pass and the task is still open.
    let ticks = h.passes();
    until_b("a few ticks", || h.passes() >= ticks + 3).await;
    assert!(canceled_reasons(&h).is_empty());

    let cards = card_updates(&h, &a_id);
    let cleared = h.clear_own_device(&a_id).await;
    assert!(cleared.was_marked && cleared.save_error.is_none());
    assert!(!h.holds_own_device(&a_id) && !b_record(&b_dir, &a_id).own_device);
    assert_eq!(canceled_reasons(&h), ["mode3_not_own_device"]);
    assert_eq!(card_updates(&h, &a_id), cards + 1, "cards sent again");
    a.until("A told", |r| state_is(r, &first, TaskState::Canceled))
        .await;
    assert_eq!(
        a_reason(&a, &first).as_deref(),
        Some("mode3_not_own_device")
    );

    // Not held: the tick ends a Mode 3 task it finds.
    let second = send(&mut a, &b, "Take your time too");
    working(&mut a, &second).await;
    make_mode3(&h);
    until_b("the tick ends it", || {
        canceled_reasons(&h) == ["mode3_not_own_device", "mode3_not_own_device"]
    })
    .await;
    // Modes 1 and 2 are untouched by the mark: a Mode 1 task runs.
    fake.script(Behaviour::complete_text("Done."));
    let third = send(&mut a, &b, "Summarise");
    a.until("COMPLETED", |r| completed(r, &third)).await;
    daemon.shutdown().await;
}

/// A held pair whose record can't be read is refused new Mode 3 tasks at
/// once; its running Mode 3 task ends only once a second read fails too,
/// with `peer_unverified` (B can't tell that the pair is verified), and
/// its cards are sent again once. Readable again, it is held again. The
/// task here is a Mode 1 task changed in the store, as above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_record_ends_running_mode3_tasks_once_read_again() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("own-unread-b"), scratch("own-unread-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let daemon = start_b(&b_dir, &fake).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    assert_eq!(
        h.set_own_device(&a_id, &shown(&b_dir, &a_id)).await,
        Ok(false)
    );
    let task = send(&mut a, &b, "Take your time");
    a.until("WORKING", |r| state_is(r, &task, TaskState::Working))
        .await;
    let store = h.orchestrator().store();
    for t in store.open_tasks().unwrap() {
        store
            .update_task(&t.task_id, |t| {
                t.mode = batonly_core::types::Mode::AHostsExecution;
                Some(Vec::new())
            })
            .unwrap();
    }
    let cards = card_updates(&h, &a_id);

    let path = b_dir.join("peers").join(format!("{a_id}.json"));
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    h.reload_peers();
    assert!(!h.holds_own_device(&a_id), "refused at once");
    until_b("the task ended", || {
        canceled_reasons(&h) == ["peer_unverified"]
    })
    .await;
    a.until("A told", |r| state_is(r, &task, TaskState::Canceled))
        .await;
    assert_eq!(a_reason(&a, &task).as_deref(), Some("peer_unverified"));
    let ticks = h.passes();
    until_b("a few ticks", || h.passes() >= ticks + 3).await;
    assert_eq!(card_updates(&h, &a_id), cards + 1, "the cards sent once");

    // Readable again: held again, and the cards say so.
    std::fs::write(&path, &good).unwrap();
    h.reload_peers();
    assert!(h.holds_own_device(&a_id));
    until_b("the cards sent again", || {
        card_updates(&h, &a_id) == cards + 2
    })
    .await;
    daemon.shutdown().await;
}

// ---------- starter status on the card (12q) ----------

/// B's connector with a Mode 2 proxy that holds a (fake) starter key, so it
/// honours starter tasks, and a short tick.
async fn start_b_with_starter(
    b_dir: &Path,
    fake: &FakeAdapter,
    card_every: Duration,
) -> batonly_connector::daemon::Daemon {
    start_b_with_starter_budget(b_dir, fake, card_every, "2.00", false).await
}

/// [`start_b_with_starter`] with `[starter] daily_budget_usd` as `budget`
/// (the file's value) and, when `multi`, more than one requester.
async fn start_b_with_starter_budget(
    b_dir: &Path,
    fake: &FakeAdapter,
    card_every: Duration,
    budget: &str,
    multi: bool,
) -> batonly_connector::daemon::Daemon {
    let proxy = batonly_proxy::Proxy::bind(batonly_proxy::ProxyConfig {
        starter_key: Some(batonly_proxy::Secret::new("sk-or-v1-FAKE-card-test-key")),
        ..batonly_proxy::ProxyConfig::default()
    })
    .await
    .unwrap();
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(50);
    o.starter_card_every = card_every;
    o.mode2_proxy = Some((
        proxy.into(),
        batonly_connector::mode2::Mode2Settings {
            starter: true,
            ..Default::default()
        },
    ));
    o.orchestrator.starter_configured = true;
    o.orchestrator.starter_daily_budget_usd = budget.parse().unwrap();
    o.sharing.multiple_requesters = multi;
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    // The starter events record only what changes after the ticker's first
    // pass (that pass primes them): a change made before it would be the
    // baseline and raise no event. Wait for that pass, not for a time.
    let h = daemon.handle();
    until_b("the ticker's first pass", || h.passes() >= 1).await;
    daemon
}

/// The grant of `peer` with `starter` (3 tasks, $0.25), as a new revision
/// B's tooling will issue (the tooling itself is a later change).
fn with_starter(
    h: &batonly_connector::daemon::DaemonHandle,
    grant_id: &Uuid7,
    tasks: Option<(u64, &str)>,
) {
    let store = h.orchestrator().store();
    let mut g = store.grant(grant_id).unwrap().unwrap();
    g.revision += 1;
    let a = g.agents[0].clone();
    g.agents[0] = a.with_starter(tasks.map(|(n, usd)| batonly_core::grant::AgentStarter {
        tasks: n,
        spend_usd: usd.parse().unwrap(),
    }));
    assert!(store.put_grant(&g).unwrap());
}

/// A starter task of `peer` that waits for B's approval, so its unit stays
/// reserved.
async fn reserve_a_starter_unit(
    h: &batonly_connector::daemon::DaemonHandle,
    peer: &DeviceId,
    grant: &batonly_core::grant::Grant,
) -> String {
    let msg = json!({"messageId": batonly_connector::ids::new_id(),
                     "contextId": "019a7a3e-5c00-7000-8000-0000000000c1",
                     "role": "ROLE_USER", "parts": [{"text": "Summarise this"}]});
    let req: batonly_core::a2a::A2aRequest = serde_json::from_value(json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {"jsonrpc": "2.0", "id": batonly_connector::ids::new_id(), "method": "SendMessage",
                "params": {"message": msg, "configuration": {"acceptedOutputModes": ["text/plain"]}}},
        "task": {"grant_id": grant.grant_id, "grant_revision": grant.revision,
                 "agent_id": "research", "skill_id": "summarise", "mode": 1}
    }))
    .unwrap();
    let r = h
        .orchestrator()
        .handle_request(peer, Some("env-starter"), req)
        .await;
    let id = r.result.as_ref().unwrap()["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no task in {r:?}"))
        .to_owned();
    let t = h.orchestrator().store().task(&id).unwrap().unwrap();
    assert_eq!(
        t.state,
        batonly_core::a2a::TaskState::AuthRequired,
        "a starter task waiting for B: {:?}",
        t.meta
    );
    id
}

fn starter_said(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> Option<String> {
    h.wire()
        .meta(&format!("cardstarter/{peer}/research"))
        .unwrap()
}

/// The card says nothing of starter until the grant has it; then it says
/// `used` (counted plus reserved), `of` and `spend_usd` from the grant, and
/// is re-sent, after the commit, with a higher `card_revision`, when a unit
/// is reserved or released; a grant that drops `starter` gets a card
/// without the field again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_starter_status_follows_the_ledger_on_the_card() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-card-b"), scratch("starter-card-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    let spec = GrantSpec {
        modes: vec![2],
        skills: [(
            "summarise".to_owned(),
            batonly_core::grant::SkillPolicy::Ask,
        )]
        .into(),
        ..GrantSpec::default()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("a card", |r| r.cards(&b).unwrap().len() == 1).await;
    let grant = a.req.grant(&b).unwrap().unwrap();
    let ticks = h.passes();
    until_b("a tick saw the grant", || h.passes() >= ticks + 3).await;
    // No starter in the grant: no status on the card, none recorded.
    assert_eq!(starter_said(&h, &a_id), None);
    let sent = card_updates(&h, &a_id);

    // B's tooling sets `starter` (a new revision): the card says 0 of 3.
    with_starter(&h, &grant.grant_id, Some((3, "0.25")));
    until_b("the starter card", || starter_said(&h, &a_id).is_some()).await;
    let said: Value = serde_json::from_str(&starter_said(&h, &a_id).unwrap()).unwrap();
    assert_eq!(said, json!({"used": 0, "of": 3, "spend_usd": "0.25"}));
    assert!(card_updates(&h, &a_id) > sent);
    // B's daily budget is nowhere on the card.
    assert!(!said.to_string().contains("2.00"));

    // A free task is reserved: the card says 1 of 3, after the commit.
    let before = card_updates(&h, &a_id);
    let g = h
        .orchestrator()
        .store()
        .grant(&grant.grant_id)
        .unwrap()
        .unwrap();
    let task = reserve_a_starter_unit(&h, &a_id, &g).await;
    until_b("used 1", || {
        starter_said(&h, &a_id)
            .is_some_and(|s| serde_json::from_str::<Value>(&s).unwrap()["used"] == 1)
    })
    .await;
    assert!(card_updates(&h, &a_id) > before);
    let unit = h
        .orchestrator()
        .store()
        .starter_unit(&task)
        .unwrap()
        .unwrap();
    assert_eq!(unit.state, batonly_connector::store::UnitState::Reserved);

    // B declines: the unit is released, the card says 0 of 3 again.
    h.orchestrator()
        .approve(&task, batonly_connector::policy::ApprovalOutcome::Denied)
        .await
        .unwrap();
    until_b("used 0", || {
        starter_said(&h, &a_id)
            .is_some_and(|s| serde_json::from_str::<Value>(&s).unwrap()["used"] == 0)
    })
    .await;

    // A grant that drops `starter` gets a card without the field.
    with_starter(&h, &grant.grant_id, None);
    until_b("no starter status", || starter_said(&h, &a_id).is_none()).await;
    daemon.shutdown().await;
}

/// Several changes in a short time share one card: at most one starter
/// `card.update` per peer per interval, so a reserve-and-cancel loop by A
/// cannot use up B's outbox.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn starter_cards_are_rate_bound_per_peer() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-rate-b"), scratch("starter-rate-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::from_secs(3600)).await;
    let h = daemon.handle();
    let spec = GrantSpec {
        modes: vec![2],
        skills: [(
            "summarise".to_owned(),
            batonly_core::grant::SkillPolicy::Ask,
        )]
        .into(),
        ..GrantSpec::default()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("a card", |r| r.cards(&b).unwrap().len() == 1).await;
    let grant = a.req.grant(&b).unwrap().unwrap();
    with_starter(&h, &grant.grant_id, Some((100, "0.25")));
    until_b("the first starter card", || {
        starter_said(&h, &a_id).is_some()
    })
    .await;
    let after_first = card_updates(&h, &a_id);
    // Ten reservations (each followed by a decline), in a loop.
    let g = h
        .orchestrator()
        .store()
        .grant(&grant.grant_id)
        .unwrap()
        .unwrap();
    for n in 0..10 {
        let t = reserve_a_starter_unit(&h, &a_id, &g).await;
        // The last one stays reserved: the count differs from what was sent.
        if n < 9 {
            h.orchestrator()
                .approve(&t, batonly_connector::policy::ApprovalOutcome::Denied)
                .await
                .unwrap();
        }
    }
    let ticks = h.passes();
    until_b("ticks", || h.passes() >= ticks + 10).await;
    assert_eq!(
        card_updates(&h, &a_id),
        after_first,
        "no more cards in the interval"
    );
    let said: Value = serde_json::from_str(&starter_said(&h, &a_id).unwrap()).unwrap();
    assert_eq!(said["used"], 0, "the card in the interval is the one sent");
    daemon.shutdown().await;
}

// ---------- starter tooling: control ops (12q PR C) ----------

/// B's starter ops through the handle, as the command queue runs them.
fn starter_op(h: &batonly_connector::daemon::DaemonHandle, body: &Value) -> Value {
    refusal_shape(h.starter_command(body))
}

/// A refused command has a `code`, its `reason` mirrors it, and it has
/// `params` and `error` (#399); `v` unchanged, for chaining.
fn refusal_shape(v: Value) -> Value {
    if v["ok"] == false {
        assert!(v["code"].is_string(), "a refusal has a code: {v}");
        assert_eq!(v["reason"], v["code"], "`reason` mirrors `code`: {v}");
        assert!(v["params"].is_object(), "a refusal has params: {v}");
        assert!(v["error"].is_string(), "a refusal has an error: {v}");
    }
    v
}

/// `starter.events` since `since`, read again until `ok` holds for its
/// events (bounded): an event is in the log by the time the change is, but a
/// test must not depend on which pass wrote it.
async fn starter_events_until(
    h: &batonly_connector::daemon::DaemonHandle,
    since: u64,
    ok: impl Fn(&[Value]) -> bool,
) -> Value {
    let end = tokio::time::Instant::now() + T;
    loop {
        let ev = starter_op(h, &json!({"op": "starter.events", "since": since}));
        if ok(ev["events"].as_array().unwrap()) || tokio::time::Instant::now() >= end {
            return ev;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Issue a mode 2 grant to `a_id` that asks for the default free tasks, and
/// wait for A to hold it.
async fn issue_with_free_tasks(
    h: &batonly_connector::daemon::DaemonHandle,
    a_id: &DeviceId,
    a_dir: &Path,
    b: &DeviceId,
) -> batonly_core::grant::Grant {
    let spec = GrantSpec {
        modes: vec![2],
        skills: [(
            "summarise".to_owned(),
            batonly_core::grant::SkillPolicy::Ask,
        )]
        .into(),
        starter: Some(batonly_connector::daemon::config::StarterAsk::default()),
        ..GrantSpec::default()
    };
    let granted = h.issue_tied(a_id, &spec).await.unwrap();
    let st = granted.agents[0].starter_policy().expect("free tasks");
    assert_eq!((st.tasks, st.spend_usd.to_string().as_str()), (3, "0.25"));
    let mut a = A::open(a_dir).await;
    a.until("a card", |r| r.cards(b).unwrap().len() == 1).await;
    granted
}

/// The grant's audit records, newest last.
fn audit_of(
    h: &batonly_connector::daemon::DaemonHandle,
    b_dir: &Path,
    grant: &batonly_core::grant::Grant,
) -> Vec<batonly_connector::audit::AuditEvent> {
    h.orchestrator().release_audit_log(&grant.grant_id);
    let log =
        batonly_connector::audit::log_path(&b_dir.join("connector").join("audit"), &grant.grant_id);
    batonly_connector::audit::verify(&log, &grant.grant_id, None)
        .unwrap()
        .into_iter()
        .map(|r| r.event)
        .collect()
}

/// `grant.issue` carries `starter`: a mode 2 grant with `{}` gets the
/// defaults; every refusal has its stable code, and a refused request issues
/// nothing; the key is tested by what is **bound**.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_issue_asks_for_free_tasks_and_every_refusal_has_its_code() {
    use batonly_connector::daemon::config::StarterAsk;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-issue-b"), scratch("starter-issue-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // Mode 2 served but no starter key bound: starter_key_missing.
    let proxy = batonly_proxy::Proxy::bind(batonly_proxy::ProxyConfig::default())
        .await
        .unwrap();
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(50);
    o.mode2_proxy = Some((
        proxy.into(),
        batonly_connector::mode2::Mode2Settings::default(),
    ));
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    let h = daemon.handle();
    let ask = |starter: Option<StarterAsk>, modes: Vec<u64>| GrantSpec {
        modes,
        starter,
        ..GrantSpec::default()
    };
    let e = h
        .issue_tied(&a_id, &ask(Some(StarterAsk::default()), vec![2]))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("starter_key_missing"), "{e}");
    assert!(h.grant_for(&a_id).unwrap().is_none(), "nothing was issued");
    daemon.shutdown().await;

    // With the key bound, each bad shape has its code.
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    let code = |e: batonly_connector::daemon::DaemonError| e.code();
    let big = StarterAsk {
        tasks: Some(101),
        spend_usd: None,
    };
    let zero = StarterAsk {
        tasks: Some(3),
        spend_usd: Some("0".into()),
    };
    let junk = StarterAsk {
        tasks: Some(3),
        spend_usd: Some("a lot".into()),
    };
    for (bad, want) in [
        (big, "starter_out_of_range"),
        (zero, "starter_out_of_range"),
        (junk, "starter_out_of_range"),
    ] {
        let e = h
            .issue_tied(&a_id, &ask(Some(bad), vec![2]))
            .await
            .unwrap_err();
        assert_eq!(code(e), Some(want));
    }
    assert!(h.grant_for(&a_id).unwrap().is_none(), "nothing was issued");
    // Over the command queue the refusal carries `reason`.
    let reply = starter_issue_over_the_queue(&b_dir, &a_id, json!({"tasks": 101})).await;
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["reason"], "starter_out_of_range", "{reply}");
    let reply = starter_issue_over_the_queue(&b_dir, &a_id, json!({})).await;
    assert_eq!(reply["ok"], true, "{reply}");
    let g = h.grant_for(&a_id).unwrap().unwrap();
    let st = g.agents[0].starter_policy().unwrap();
    assert_eq!((st.tasks, st.spend_usd.to_string()), (3, "0.25".to_owned()));
    // The reply tells B what free tasks could cost (and the budget).
    assert_eq!(
        reply["starter_exposure"],
        json!({"per_person_usd": "0.75", "daily_budget_usd": "2.00"}),
        "{reply}"
    );
    daemon.shutdown().await;
}

/// `grant.issue` over the queue with `starter` in a mode 2 spec.
async fn starter_issue_over_the_queue(b_dir: &Path, a: &DeviceId, starter: Value) -> Value {
    let spec = json!({"modes": [2], "starter": starter, "expect_new": true});
    let CommandOutcome::Done(v) = submit_command(
        b_dir,
        &json!({"op": "grant.issue", "peer": a, "spec": spec}),
        T,
    )
    .await
    .unwrap() else {
        panic!("queued")
    };
    refusal_shape(v)
}

/// `starter.status`, `starter.reset` (with its audit entry and the card
/// re-issued), the events, and the errors.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn starter_status_reset_events_and_errors() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-ops-b"), scratch("starter-ops-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // A long interval: the only card sent soon after a change is the one the
    // op itself sends.
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::from_secs(3600)).await;
    let h = daemon.handle();
    let grant = issue_with_free_tasks(&h, &a_id, &a_dir, &b).await;
    // The status before anything is used.
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["ok"], true, "{s}");
    let bud = &s["starter_budget"];
    assert_eq!(bud["daily_budget_usd"], "2.00");
    assert_eq!(bud["spent_today_usd"], "0.00");
    assert_eq!(bud["reserved_usd"], "0.00");
    assert_eq!(bud["paused"], false);
    assert_eq!(bud["key"], "ok");
    assert!(bud["resets_at"].is_string() && bud["day"].is_string());
    assert_eq!(s["warnings"], json!([]));
    let row = &s["requesters"][0];
    assert_eq!(row["peer"], a_id.to_string());
    assert_eq!(
        row["agents"][0]["starter"],
        json!({"tasks": 3, "spend_usd": "0.25", "counted": 0, "reserved": 0,
               "remaining": 3, "spent_usd": "0.00"})
    );
    // The key itself is nowhere in the answer.
    assert!(!s.to_string().contains("FAKE-card-test-key"));

    // One unit reserved (a task waiting for B), then counted (it works).
    let g = h
        .orchestrator()
        .store()
        .grant(&grant.grant_id)
        .unwrap()
        .unwrap();
    let task = reserve_a_starter_unit(&h, &a_id, &g).await;
    let s = starter_op(&h, &json!({"op": "starter.status", "peer": a_id}));
    assert_eq!(s["requesters"][0]["agents"][0]["starter"]["reserved"], 1);
    assert_eq!(s["requesters"][0]["agents"][0]["starter"]["remaining"], 2);
    assert_eq!(s["starter_budget"]["reserved_usd"], "0.25");
    h.orchestrator()
        .store()
        .update_task(&task, |t| {
            t.state = batonly_core::a2a::TaskState::Working;
            t.started_at = Some(t.updated_at);
            Some(vec![])
        })
        .unwrap();
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    let st = &s["requesters"][0]["agents"][0]["starter"];
    assert_eq!(
        (st["counted"].clone(), st["reserved"].clone()),
        (json!(1), json!(0))
    );
    let rid = h
        .orchestrator()
        .store()
        .requester_for_device(&a_id)
        .unwrap()
        .unwrap()
        .to_string();

    // `connector activity` names the free task and who pays.
    let act = batonly_connector::daemon::activity::activity(
        &b_dir,
        batonly_connector::daemon::activity::ActivityQuery::default(),
        Timestamp::now(),
    )
    .unwrap();
    let shown = act
        .running
        .iter()
        .chain(&act.waiting)
        .find(|t| t.task_id == task)
        .unwrap_or_else(|| panic!("the starter task is listed: {act:?}"));
    let pays = shown.starter.as_ref().expect("a starter task says so");
    assert_eq!(
        (pays.used, pays.of, pays.cap_usd.to_string()),
        (1, 3, "0.25".to_owned())
    );

    // Events so far: a change to 1 reserved, then 1 counted; seq rises by 1.
    let ev = starter_events_until(&h, 0, |rows| {
        rows.iter()
            .filter(|e| e["type"] == "starter.changed")
            .count()
            >= 2
    })
    .await;
    let rows = ev["events"].as_array().unwrap();
    let changed: Vec<&Value> = rows
        .iter()
        .filter(|e| e["type"] == "starter.changed")
        .collect();
    assert!(changed.len() >= 2, "{ev}");
    let last = changed.last().unwrap();
    assert_eq!(last["requester_id"], rid);
    assert_eq!(last["agent_id"], "research");
    assert_eq!(
        last["data"],
        json!({"counted": 1, "reserved": 0, "remaining": 2})
    );
    for (i, e) in rows.iter().enumerate() {
        assert_eq!(
            e["seq"].as_u64().unwrap(),
            rows[0]["seq"].as_u64().unwrap() + i as u64
        );
    }
    let seq = ev["seq"].as_u64().unwrap();

    // Reset: the count goes to 0 and the card is re-issued at once.
    let sent = card_updates(&h, &a_id);
    let r = starter_op(
        &h,
        &json!({"op": "starter.reset", "peer": a_id, "agent_id": "research"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["requester_id"], rid);
    assert_eq!(
        r["reset"],
        json!([{"agent_id": "research", "counted_before": 1}])
    );
    assert!(card_updates(&h, &a_id) > sent, "the card was re-issued");
    let said: Value = serde_json::from_str(&starter_said(&h, &a_id).unwrap()).unwrap();
    assert_eq!(said["used"], 0);
    let ev = starter_events_until(&h, seq, |rows| {
        rows.iter()
            .any(|e| e["type"] == "starter.changed" && e["data"]["counted"] == 0)
    })
    .await;
    assert!(
        ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "starter.changed" && e["data"]["counted"] == 0),
        "{ev}"
    );
    // Again: nothing changes (idempotent), and the requester ID works too.
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        r["reset"],
        json!([{"agent_id": "research", "counted_before": 0}])
    );
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["requesters"][0]["agents"][0]["starter"]["counted"], 0);
    // Today's budget record is not lowered by a reset.
    assert_eq!(s["starter_budget"]["spent_today_usd"], "0.00");

    // Each reset is in the grant's audit log.
    let resets: Vec<_> = audit_of(&h, &b_dir, &grant)
        .into_iter()
        .filter_map(|e| match e {
            batonly_connector::audit::AuditEvent::StarterReset {
                counted_before,
                reset_gen,
                agent_id,
                ..
            } => Some((agent_id, counted_before, reset_gen)),
            _ => None,
        })
        .collect();
    assert_eq!(
        resets,
        [("research".to_owned(), 1, 1), ("research".to_owned(), 0, 2)]
    );

    // Errors, each with its stable code, none changing anything.
    let unknown_peer = starter_op(
        &h,
        &json!({"op": "starter.reset", "peer": "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}),
    );
    assert_eq!(unknown_peer["ok"], false);
    assert_eq!(unknown_peer["reason"], "starter_unknown_requester");
    let bad_id = starter_op(
        &h,
        &json!({"op": "starter.reset", "requester_id": "rq-nope"}),
    );
    assert_eq!(bad_id["reason"], "starter_unknown_requester");
    let nobody = starter_op(&h, &json!({"op": "starter.reset"}));
    assert_eq!(nobody["reason"], "starter_unknown_requester");
    let bad_agent = starter_op(
        &h,
        &json!({"op": "starter.reset", "peer": a_id, "agent_id": "nope"}),
    );
    assert_eq!(bad_agent["reason"], "starter_unknown_agent");
    let unknown_op = starter_op(&h, &json!({"op": "starter.nope"}));
    assert_eq!(unknown_op["ok"], false);
    daemon.shutdown().await;
}

/// The budget, the pause flag and the key-failed flag: `set_budget` ("0"
/// pauses, and so does `pause`), `resume` (which also clears the failed-key
/// mark), their audit entries, the 80% and 100% events and warnings, a
/// paused connector refusing a free task, and the settings surviving a
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn starter_budget_pause_resume_and_the_key_flag() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-bud-b"), scratch("starter-bud-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    let grant = issue_with_free_tasks(&h, &a_id, &a_dir, &b).await;
    let g = h
        .orchestrator()
        .store()
        .grant(&grant.grant_id)
        .unwrap()
        .unwrap();
    let paused = |h: &batonly_connector::daemon::DaemonHandle| {
        starter_op(h, &json!({"op": "starter.status"}))["starter_budget"]["paused"].clone()
    };

    // A bad budget changes nothing.
    for bad in [
        json!("abc"),
        json!("-1"),
        json!("1001"),
        json!(2),
        json!(null),
    ] {
        let r = starter_op(
            &h,
            &json!({"op": "starter.set_budget", "daily_budget_usd": bad}),
        );
        assert_eq!(r["ok"], false, "{bad}");
        assert_eq!(r["reason"], "starter_bad_budget", "{bad}");
    }
    let r = starter_op(&h, &json!({"op": "starter.set_budget"}));
    assert_eq!(r["reason"], "starter_bad_budget");
    assert_eq!(paused(&h), false);
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["daily_budget_usd"], "2.00");

    // "0" pauses; a free task is then refused `starter_unavailable`.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0"}),
    );
    assert_eq!(
        (r["ok"].clone(), r["paused"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(paused(&h), true);
    let t = starter_request(&h, &a_id, &g).await;
    assert_eq!(
        (t.state, t.meta.get("reason").and_then(Value::as_str)),
        (
            batonly_core::a2a::TaskState::Rejected,
            Some("starter_unavailable")
        )
    );
    // A positive budget lifts the pause that "0" made.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0.30"}),
    );
    assert_eq!(r["paused"], false);
    assert_eq!(r["daily_budget_usd"], "0.30");
    // A pause by hand holds across a budget change; resume ends it.
    assert_eq!(
        starter_op(&h, &json!({"op": "starter.pause"}))["paused"],
        true
    );
    assert_eq!(
        starter_op(&h, &json!({"op": "starter.pause"}))["paused"],
        true,
        "twice is fine"
    );
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0.30"}),
    );
    assert_eq!(r["paused"], true, "the pause B set holds");
    // Pause by hand, then a budget of 0, then an amount: still paused.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0"}),
    );
    assert_eq!(r["paused"], true);
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0.30"}),
    );
    assert_eq!(
        r["paused"], true,
        "the budget never lifts a pause set by hand"
    );
    assert_eq!(
        starter_op(&h, &json!({"op": "starter.resume"}))["paused"],
        false
    );
    assert_eq!(
        starter_op(&h, &json!({"op": "starter.resume"}))["paused"],
        false,
        "twice is fine"
    );

    // 83% of $0.30 held by one free task: a low level event; at $0.25 it is
    // reached, with its warning.
    let task = reserve_a_starter_unit(&h, &a_id, &g).await;
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["warnings"], json!([]));
    let ev = starter_events_until(&h, 0, |rows| {
        rows.iter()
            .any(|e| e["type"] == "starter.budget" && e["data"]["level"] == "low")
    })
    .await;
    assert!(
        ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "starter.budget" && e["data"]["level"] == "low"),
        "{ev}"
    );
    starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0.25"}),
    );
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["warnings"][0]["code"], "starter_budget_reached", "{s}");
    assert_eq!(s["warnings"][0]["params"]["spent_usd"], "0.25");
    let ev = starter_events_until(&h, 0, |rows| {
        rows.iter()
            .any(|e| e["type"] == "starter.budget" && e["data"]["level"] == "reached")
    })
    .await;
    assert!(
        ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "starter.budget" && e["data"]["level"] == "reached"),
        "{ev}"
    );
    h.orchestrator()
        .approve(&task, batonly_connector::policy::ApprovalOutcome::Denied)
        .await
        .unwrap();

    // The key: failed, shown with its status, until `starter.resume`.
    h.orchestrator().test_mark_starter_key_failed(402);
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["key"], "failed");
    assert_eq!(
        s["warnings"],
        json!([{"code": "starter_key_failed", "params": {"status": 402}}])
    );
    let ev = starter_events_until(&h, 0, |rows| {
        rows.iter().any(|e| e["type"] == "starter.key_failed")
    })
    .await;
    let failed: Vec<&Value> = ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "starter.key_failed")
        .collect();
    assert_eq!(failed.len(), 1, "{ev}");
    assert_eq!(failed[0]["data"]["status"], 402);
    assert!(h.orchestrator().starter_key_failed());
    let r = starter_op(&h, &json!({"op": "starter.resume"}));
    assert_eq!(r["key_failed_cleared"], true);
    assert!(
        !h.orchestrator().starter_key_failed(),
        "resume cleared the flag"
    );
    let r = starter_op(&h, &json!({"op": "starter.resume"}));
    assert_eq!(r["key_failed_cleared"], false);
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["key"], "ok");

    // Connector-wide changes are on B's log only: nothing of the budget or
    // of a pause is in the grant's audit log.
    assert!(
        audit_of(&h, &b_dir, &grant)
            .iter()
            .all(|e| !matches!(e, batonly_connector::audit::AuditEvent::StarterReset { .. })),
        "no reset was made here"
    );
    let log = std::fs::read_to_string(batonly_connector::audit::log_path(
        &b_dir.join("connector").join("audit"),
        &grant.grant_id,
    ))
    .unwrap();
    assert!(!log.contains("starter_control") && !log.contains("daily_budget_usd"));

    // A pause and the budget B set survive a restart.
    starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "1.25"}),
    );
    starter_op(&h, &json!({"op": "starter.pause"}));
    daemon.shutdown().await;
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["daily_budget_usd"], "1.25");
    assert_eq!(s["starter_budget"]["paused"], true);
    daemon.shutdown().await;
}

/// `starter.reset_day` moves the budget record to the current local day
/// whatever B names; it never takes a day from the request; twice is the
/// same as once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starter_reset_day_uses_the_clock_not_the_request() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-day-b"), scratch("starter-day-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    let today = starter_op(&h, &json!({"op": "starter.status"}))["starter_budget"]["day"].clone();
    // A clock that ran forward: a later day was recorded.
    h.orchestrator()
        .store()
        .starter_note_day("2099-01-01")
        .unwrap();
    assert_eq!(
        h.orchestrator()
            .store()
            .starter_latest_day()
            .unwrap()
            .as_deref(),
        Some("2099-01-01")
    );
    // A day in the request is ignored.
    let r = starter_op(&h, &json!({"op": "starter.reset_day", "day": "2000-01-01"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["day"], today);
    assert_eq!(
        h.orchestrator().store().starter_latest_day().unwrap(),
        today.as_str().map(str::to_owned)
    );
    let r = starter_op(&h, &json!({"op": "starter.reset_day"}));
    assert_eq!(
        (r["ok"].clone(), r["folded"].clone()),
        (json!(true), json!(0))
    );
    daemon.shutdown().await;
}

/// A starter candidate's request, answered: the task as stored.
async fn starter_request(
    h: &batonly_connector::daemon::DaemonHandle,
    peer: &DeviceId,
    grant: &batonly_core::grant::Grant,
) -> batonly_connector::store::TaskRecord {
    let msg = json!({"messageId": batonly_connector::ids::new_id(),
                     "contextId": "019a7a3e-5c00-7000-8000-0000000000c2",
                     "role": "ROLE_USER", "parts": [{"text": "Summarise this"}]});
    let req: batonly_core::a2a::A2aRequest = serde_json::from_value(json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {"jsonrpc": "2.0", "id": batonly_connector::ids::new_id(), "method": "SendMessage",
                "params": {"message": msg, "configuration": {"acceptedOutputModes": ["text/plain"]}}},
        "task": {"grant_id": grant.grant_id, "grant_revision": grant.revision,
                 "agent_id": "research", "skill_id": "summarise", "mode": 1}
    }))
    .unwrap();
    let r = h
        .orchestrator()
        .handle_request(peer, Some("env-starter-2"), req)
        .await;
    let id = r.result.as_ref().unwrap()["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no task in {r:?}"))
        .to_owned();
    h.orchestrator().store().task(&id).unwrap().unwrap()
}

/// Run a command through the queue as if it had waited `age_s` seconds
/// (negative: stamped in the future); its answer.
async fn aged_command(
    h: &batonly_connector::daemon::DaemonHandle,
    body: &Value,
    age_s: i64,
) -> Value {
    let created = Timestamp::now().plus_seconds(-age_s);
    let body = batonly_connector::daemon::with_user_confirmation(body);
    let n = h.wire().enqueue_command(&body, created).unwrap();
    let mut result = None;
    until_b("the command answered", || {
        result = h.wire().command_result(n).unwrap();
        result.is_some()
    })
    .await;
    result.unwrap()
}

/// 12Q-C-03: the starter commands that raise what B can be charged or move
/// its records lapse when they waited in the queue, or are dated in the
/// future, and change nothing; `starter.pause` may wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aged_starter_command_lapses_and_changes_nothing() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-lapse-b"), scratch("starter-lapse-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    // Paused by a command that may wait.
    let r = aged_command(&h, &json!({"op": "starter.pause"}), 3600).await;
    assert_eq!(r["ok"], true, "{r}");
    let paused = |h: &batonly_connector::daemon::DaemonHandle| {
        starter_op(h, &json!({"op": "starter.status"}))["starter_budget"].clone()
    };
    assert_eq!(paused(&h)["paused"], true);
    for (body, age) in [
        (json!({"op": "starter.resume"}), 3600),
        (json!({"op": "starter.resume"}), -3600),
        (
            json!({"op": "starter.set_budget", "daily_budget_usd": "9"}),
            3600,
        ),
        (json!({"op": "starter.reset", "peer": "x"}), 3600),
        (json!({"op": "starter.reset_day"}), 3600),
    ] {
        let r = aged_command(&h, &body, age).await;
        assert_eq!(r["ok"], false, "{body}: {r}");
        assert_eq!(r["code"], "lapsed", "{body}: {r}");
        assert!(
            r["error"].as_str().unwrap().contains("waited too long"),
            "{r}"
        );
    }
    let b = paused(&h);
    assert_eq!(
        (b["paused"].clone(), b["daily_budget_usd"].clone()),
        (json!(true), json!("2.00"))
    );
    // The same commands, fresh, run.
    let r = aged_command(&h, &json!({"op": "starter.resume"}), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(paused(&h)["paused"], false);
    daemon.shutdown().await;
}

/// 12Q-C-01: the connector keeps a `kept_starter` entry only when the live
/// revision has exactly that `starter`; a new grant, an agent that had
/// none, and other numbers than stored are each refused with nothing
/// issued, with or without a key bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connector_decides_what_a_kept_starter_is() {
    use batonly_connector::daemon::config::StarterAsk;
    use batonly_core::grant::AgentStarter;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-kept-b"), scratch("starter-kept-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let kept = |tasks: u64, usd: &str| GrantSpec {
        modes: vec![2],
        kept_starter: [(
            "research".to_owned(),
            AgentStarter {
                tasks,
                spend_usd: usd.parse().unwrap(),
            },
        )]
        .into(),
        ..GrantSpec::default()
    };

    // No key bound: a kept entry on a new grant is not a way around it.
    let proxy = batonly_proxy::Proxy::bind(batonly_proxy::ProxyConfig::default())
        .await
        .unwrap();
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(50);
    o.mode2_proxy = Some((
        proxy.into(),
        batonly_connector::mode2::Mode2Settings::default(),
    ));
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    let h = daemon.handle();
    let e = h.issue_tied(&a_id, &kept(3, "0.25")).await.unwrap_err();
    assert_eq!(e.code(), Some("starter_not_kept"), "{e}");
    assert!(h.grant_for(&a_id).unwrap().is_none(), "nothing was issued");
    daemon.shutdown().await;

    let daemon = start_b_with_starter(&b_dir, &fake, Duration::ZERO).await;
    let h = daemon.handle();
    // A new grant, key bound: still refused.
    let e = h.issue_tied(&a_id, &kept(3, "0.25")).await.unwrap_err();
    assert_eq!(e.code(), Some("starter_not_kept"), "{e}");
    assert!(h.grant_for(&a_id).unwrap().is_none());
    // A live grant whose agent has no free tasks: not added through "kept".
    let plain = GrantSpec {
        modes: vec![2],
        ..GrantSpec::default()
    };
    h.issue_tied(&a_id, &plain).await.unwrap();
    let e = h.issue_tied(&a_id, &kept(3, "0.25")).await.unwrap_err();
    assert_eq!(e.code(), Some("starter_not_kept"), "{e}");
    assert_eq!(h.grant_for(&a_id).unwrap().unwrap().revision, 1);
    // Free tasks asked for properly; then "kept" must match exactly.
    let asked = GrantSpec {
        starter: Some(StarterAsk::default()),
        ..plain
    };
    h.issue_tied(&a_id, &asked).await.unwrap();
    for (n, usd) in [(5, "0.25"), (3, "0.10"), (1, "0.25")] {
        let e = h.issue_tied(&a_id, &kept(n, usd)).await.unwrap_err();
        assert_eq!(e.code(), Some("starter_not_kept"), "{n} {usd}: {e}");
    }
    let g = h.issue_tied(&a_id, &kept(3, "0.25")).await.unwrap();
    assert_eq!(g.revision, 3);
    assert_eq!(g.agents[0].starter_policy().unwrap().tasks, 3);
    daemon.shutdown().await;
}

/// 12Q-C-02: a runtime budget is kept across a restart only while it is
/// lower than the file's value and the file is unchanged; any other stored
/// budget is deleted, so it never comes back when the file returns to an
/// earlier value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_budget_is_kept_only_while_lower_and_never_comes_back() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-restore-b"), scratch("starter-restore-a"));
    let (_b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let budget = |d: &batonly_connector::daemon::DaemonHandle| {
        starter_op(d, &json!({"op": "starter.status"}))["starter_budget"]["daily_budget_usd"]
            .clone()
    };
    let run = async |file: &str, set: Option<&str>| {
        let d = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, file, false).await;
        let h = d.handle();
        let at_start = budget(&h);
        if let Some(v) = set {
            let r = starter_op(
                &h,
                &json!({"op": "starter.set_budget", "daily_budget_usd": v}),
            );
            assert_eq!(r["persisted"], true, "{r}");
        }
        d.shutdown().await;
        at_start
    };
    // 10 set at runtime on a file of 2.00 (higher than the file).
    assert_eq!(run("2.00", Some("10")).await, "2.00");
    // The file was edited to 1.00: the file wins, the old 10 is gone.
    assert_eq!(run("1.00", None).await, "1.00");
    // The file back at 2.00: it is 2.00, not the old 10.
    assert_eq!(run("2.00", None).await, "2.00");
    // A lower runtime budget is kept while the file is unchanged...
    assert_eq!(run("2.00", Some("0.50")).await, "2.00");
    assert_eq!(run("2.00", None).await, "0.50");
    // ...and the file wins as soon as it is edited, whichever way.
    assert_eq!(run("3.00", None).await, "3.00");
    assert_eq!(run("2.00", None).await, "2.00");
    // A budget of 0 is lower than the file's: it is kept (a pause).
    assert_eq!(run("2.00", Some("0")).await, "2.00");
    assert_eq!(run("2.00", None).await, "0");
}

/// 12Q-C-04: a reset is written to the grant of the person it names and no
/// other; for a person whose device has ended there is nothing to write
/// and no other grant's log is touched. 12Q-C-14 and a reset while a unit
/// is reserved: the reserved unit stays, then counts and settles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_reset_is_audited_for_its_own_person_only() {
    use batonly_connector::audit::AuditEvent;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("starter-scope-b");
    let (a1_dir, a2_dir) = (scratch("starter-scope-a1"), scratch("starter-scope-a2"));
    let (b, a1) = pair(&relay, &b_dir, &a1_dir).await;
    let (_, a2) = pair(&relay, &b_dir, &a2_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", true).await;
    let h = daemon.handle();
    let g1 = issue_with_free_tasks(&h, &a1, &a1_dir, &b).await;
    let g2 = issue_with_free_tasks(&h, &a2, &a2_dir, &b).await;
    let (g1, g2) = {
        let s = h.orchestrator().store();
        (
            s.grant(&g1.grant_id).unwrap().unwrap(),
            s.grant(&g2.grant_id).unwrap().unwrap(),
        )
    };
    let t1 = reserve_a_starter_unit(&h, &a1, &g1).await;
    let _t2 = reserve_a_starter_unit(&h, &a2, &g2).await;
    let rid1 = h
        .orchestrator()
        .store()
        .requester_for_device(&a1)
        .unwrap()
        .unwrap()
        .to_string();
    let resets = |g: &batonly_core::grant::Grant| {
        audit_of(&h, &b_dir, g)
            .into_iter()
            .filter(|e| matches!(e, AuditEvent::StarterReset { .. }))
            .count()
    };
    // A reset while a unit is reserved: the reservation stays.
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid1}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["audited"], true);
    assert_eq!((resets(&g1), resets(&g2)), (1, 0));
    let s = starter_op(&h, &json!({"op": "starter.status", "peer": a1}));
    let st = &s["requesters"][0]["agents"][0]["starter"];
    assert_eq!(
        (st["counted"].clone(), st["reserved"].clone()),
        (json!(0), json!(1))
    );
    // It then works and counts once, and settles.
    h.orchestrator()
        .store()
        .update_task(&t1, |t| {
            t.state = batonly_core::a2a::TaskState::Working;
            t.started_at = Some(t.updated_at);
            Some(vec![])
        })
        .unwrap();
    let s = starter_op(&h, &json!({"op": "starter.status", "peer": a1}));
    let st = &s["requesters"][0]["agents"][0]["starter"];
    assert_eq!(
        (
            st["counted"].clone(),
            st["reserved"].clone(),
            st["remaining"].clone()
        ),
        (json!(1), json!(0), json!(2))
    );
    // The counted_before in the reply and the audit entry is the count that
    // was there.
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid1}));
    assert_eq!(
        r["reset"],
        json!([{"agent_id": "research", "counted_before": 1}])
    );
    assert_eq!((resets(&g1), resets(&g2)), (2, 0));
    // The person's mapping ends: a reset by requester_id writes nowhere
    // else, whatever it finds.
    h.orchestrator()
        .store()
        .end_requester_of_device(&a1, Timestamp::now())
        .unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid1}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        (resets(&g1), resets(&g2)),
        (2, 0),
        "no other grant's log was written"
    );
    daemon.shutdown().await;
}

/// D-6: a grant that cannot be read is not "no grant": the reset answers
/// `starter_audit_failed` and changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_reset_with_an_unreadable_grant_is_refused() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-audfail-b"), scratch("starter-audfail-a"));
    let (b, a1) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", true).await;
    let h = daemon.handle();
    let g = issue_with_free_tasks(&h, &a1, &a_dir, &b).await;
    let g = h
        .orchestrator()
        .store()
        .grant(&g.grant_id)
        .unwrap()
        .unwrap();
    let _t = reserve_a_starter_unit(&h, &a1, &g).await;
    let conn = rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite")).unwrap();
    let n = conn
        .execute(
            "UPDATE grants SET doc = '{' WHERE grant_id = ?1",
            [g.grant_id.as_str()],
        )
        .unwrap();
    assert_eq!(n, 1);
    assert!(h.grant_for(&a1).is_err());
    let r = starter_op(&h, &json!({"op": "starter.reset", "peer": a1}));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    daemon.shutdown().await;
}

/// 12Q-C-12: a single free-task cap above today's daily budget is refused
/// (`starter_out_of_range`); a per-person total above it is a warning.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cap_above_the_daily_budget_is_refused_and_a_total_above_it_warned() {
    use batonly_connector::daemon::config::StarterAsk;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-cap-b"), scratch("starter-cap-a"));
    let (_b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "1.00", false).await;
    let h = daemon.handle();
    let reply = |starter: Value| {
        let b_dir = b_dir.clone();
        let a_id = a_id.clone();
        async move {
            let spec = json!({"modes": [2], "starter": starter, "expect_new": true});
            let CommandOutcome::Done(v) = submit_command(
                &b_dir,
                &json!({"op": "grant.issue", "peer": a_id, "spec": spec}),
                T,
            )
            .await
            .unwrap() else {
                panic!("queued")
            };
            v
        }
    };
    let v = reply(json!({"tasks": 1, "spend_usd": "1.50"})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["reason"], "starter_out_of_range");
    assert!(v["error"].as_str().unwrap().contains("never run"), "{v}");
    assert!(h.grant_for(&a_id).unwrap().is_none());
    // 5 tasks of $0.50 = $2.50 for one person: issued, with a warning.
    let v = reply(json!({"tasks": 5, "spend_usd": "0.50"})).await;
    assert_eq!(v["ok"], true, "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("more than your daily budget"), "{w}");
    assert_eq!(v["starter_exposure"]["per_person_usd"], "2.50");
    let _ = StarterAsk::default();
    daemon.shutdown().await;
}

/// The kinds of the connector audit file's records, with the ops of the
/// control entries.
fn connector_audit_kinds(b_dir: &Path) -> Vec<String> {
    let c = batonly_connector::daemon::inspect::connector_audit(b_dir).unwrap();
    let Some(check) = c.check else {
        return Vec::new();
    };
    assert!(check.problem.is_none(), "{:?}", check.problem);
    check
        .records
        .into_iter()
        .map(|r| match r.event {
            batonly_connector::audit::AuditEvent::StarterControl { op, .. } => op,
            batonly_connector::audit::AuditEvent::StarterReset { .. } => "reset_intent".to_owned(),
            batonly_connector::audit::AuditEvent::StarterResetResult { done, .. } => {
                if done { "reset_done" } else { "reset_failed" }.to_owned()
            }
            batonly_connector::audit::AuditEvent::LogRestarted { .. } => "log_restarted".to_owned(),
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

/// D-3 (#798): connector-wide changes go to the connector audit file, B's
/// alone: in the connector directory beside (not in) the grants' `audit/`
/// directory, owner-only, with the grant logs' integrity; a raise or a
/// resume is refused when its entry cannot be written, a pause or a lowered
/// budget goes ahead; a torn tail is cut and a corrupt file is set aside.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn connector_wide_changes_are_audited_in_the_connector_file_and_fail_closed() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-caud-b"), scratch("starter-caud-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", false).await;
    let h = daemon.handle();
    let g = issue_with_free_tasks(&h, &a_id, &a_dir, &b).await;
    let file = batonly_connector::audit::connector_log_path(&b_dir.join("connector"));
    assert!(!file.exists(), "created by its first entry");

    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "3"}),
    );
    assert_eq!(
        (r["ok"].clone(), r["audited"].clone()),
        (json!(true), json!(true)),
        "{r}"
    );
    starter_op(&h, &json!({"op": "starter.pause"}));
    let r = starter_op(&h, &json!({"op": "starter.resume"}));
    assert_eq!(r["audited"], true, "{r}");
    starter_op(&h, &json!({"op": "starter.reset_day"}));
    assert_eq!(
        connector_audit_kinds(&b_dir),
        ["set_budget", "pause", "resume", "reset_day"]
    );
    let c = batonly_connector::daemon::inspect::connector_audit(&b_dir).unwrap();
    let recs = c.check.unwrap().records;
    assert!(matches!(
        &recs[0].event,
        batonly_connector::audit::AuditEvent::StarterControl {
            old_budget_usd: Some(o), new_budget_usd: Some(n), ..
        } if o == "2.00" && n == "3"
    ));
    assert!(c.head.is_some(), "the connector stored an anchor");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // Not in the grants' audit directory, not in the grant's log.
    let names: Vec<String> = std::fs::read_dir(b_dir.join("connector").join("audit"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|n| !n.contains("connector-audit")),
        "{names:?}"
    );
    let log = std::fs::read_to_string(batonly_connector::audit::log_path(
        &b_dir.join("connector").join("audit"),
        &g.grant_id,
    ))
    .unwrap();
    assert!(!log.contains("set_budget") && !log.contains("daily_budget"));

    // A torn last line is cut off, as a grant's log does.
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        f.write_all(b"{\"v\":1,\"seq\":5").unwrap();
    }
    starter_op(&h, &json!({"op": "starter.pause"}));
    assert_eq!(
        connector_audit_kinds(&b_dir),
        ["set_budget", "pause", "resume", "reset_day", "pause"]
    );

    // The file cannot be written (a directory is in its place): a raise and
    // a resume are refused and change nothing; a pause and a lower budget
    // go ahead and say so.
    let saved = b_dir.join("connector").join("saved-audit");
    std::fs::rename(&file, &saved).unwrap();
    std::fs::create_dir(&file).unwrap();
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "9"}),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["daily_budget_usd"], "3");
    assert_eq!(s["starter_budget"]["paused"], true, "the pause stays");
    let r = starter_op(&h, &json!({"op": "starter.resume"}));
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    let s = starter_op(&h, &json!({"op": "starter.status"}));
    assert_eq!(s["starter_budget"]["paused"], true, "nothing resumed");
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "1"}),
    );
    assert_eq!(
        (r["ok"].clone(), r["audited"].clone()),
        (json!(true), json!(false)),
        "{r}"
    );
    assert!(
        r["warning"]
            .as_str()
            .unwrap()
            .contains("not in the connector audit file")
    );
    let r = starter_op(&h, &json!({"op": "starter.pause"}));
    assert_eq!(
        (r["ok"].clone(), r["audited"].clone()),
        (json!(true), json!(false)),
        "{r}"
    );
    // reset_day lifts the block while the clock is behind: it is refused
    // too, and the day does not move.
    let r = starter_op(&h, &json!({"op": "starter.reset_day"}));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&saved, &file).unwrap();

    // A file that does not verify is set aside, kept as it was, and a new
    // one begins with a record naming it; the reply says so.
    let before = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, before.replacen("\"pause\"", "\"resume\"", 1)).unwrap();
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "2"}),
    );
    assert_eq!(r["audited"], true, "{r}");
    assert!(
        r["warning"]
            .as_str()
            .unwrap()
            .contains("a new one was started"),
        "{r}"
    );
    assert_eq!(
        connector_audit_kinds(&b_dir),
        ["log_restarted", "set_budget"]
    );
    // It verifies against its stored head, and no plan is left.
    let c = batonly_connector::daemon::inspect::connector_audit(&b_dir).unwrap();
    let check = c.check.unwrap();
    assert!(
        batonly_connector::daemon::inspect::connector_anchor_problems(
            &check.records,
            c.head.as_ref()
        )
        .is_empty()
    );
    assert!(!batonly_connector::audit::restart_plan_path(&file).exists());
    let aside: Vec<String> = std::fs::read_dir(b_dir.join("connector"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("connector-audit.jsonl.set-aside-"))
        .collect();
    assert_eq!(aside.len(), 1, "{aside:?}");
    daemon.shutdown().await;
}

/// D-3 and D-5 (#798): a reset is written before it runs and a second entry
/// says it happened (with the count its transaction read); a reset that
/// failed in the store says so and no entry claims it; a person with no
/// grant has both entries in the connector file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_reset_is_recorded_before_and_after_and_never_as_done_when_it_failed() {
    use batonly_connector::audit::AuditEvent;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-rorder-b"), scratch("starter-rorder-a"));
    let (b, a1) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", false).await;
    let h = daemon.handle();
    let g = issue_with_free_tasks(&h, &a1, &a_dir, &b).await;
    let g = h
        .orchestrator()
        .store()
        .grant(&g.grant_id)
        .unwrap()
        .unwrap();
    let _t = reserve_a_starter_unit(&h, &a1, &g).await;
    let rid = h
        .orchestrator()
        .store()
        .requester_for_device(&a1)
        .unwrap()
        .unwrap()
        .to_string();
    let tail = |h: &batonly_connector::daemon::DaemonHandle| {
        audit_of(h, &b_dir, &g)
            .into_iter()
            .filter_map(|e| match e {
                AuditEvent::StarterReset { .. } => Some("intent".to_owned()),
                AuditEvent::StarterResetResult {
                    done,
                    counted_before,
                    ..
                } => Some(format!("result done={done} before={counted_before:?}")),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    // A store error in the reset: the intent is there, then a "not done".
    let conn = rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_reset BEFORE UPDATE ON starter_ledger
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["reason"], "starter_store_error", "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("nothing was reset"),
        "{r}"
    );
    assert_eq!(tail(&h), ["intent", "result done=false before=None"]);
    conn.execute_batch("DROP TRIGGER no_reset").unwrap();

    // A reset that works: intent, then done with the transaction's count.
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["audited"], true);
    assert_eq!(r["connector_audited"], false);
    assert_eq!(
        tail(&h),
        [
            "intent",
            "result done=false before=None",
            "intent",
            "result done=true before=Some(0)"
        ]
    );
    assert!(
        connector_audit_kinds(&b_dir).is_empty(),
        "nothing in the connector file"
    );

    // No grant to write in: both entries go to the connector file, the
    // grant's log is untouched, and a connector file that cannot be written
    // refuses the reset.
    h.orchestrator()
        .store()
        .end_requester_of_device(&a1, Timestamp::now())
        .unwrap();
    // Once the person's device ended, the store has no ledger row to reset:
    // no intent is written (nothing to record), nothing changes, and a
    // connector file that could not be written does not matter.
    let file = batonly_connector::audit::connector_log_path(&b_dir.join("connector"));
    std::fs::create_dir(&file).unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["reset"], json!([]), "{r}");
    assert_eq!(r["connector_audited"], false, "{r}");
    std::fs::remove_dir(&file).unwrap();
    assert!(connector_audit_kinds(&b_dir).is_empty());
    assert_eq!(tail(&h).len(), 4, "the grant's log is untouched");
    daemon.shutdown().await;
}

/// D-8 (#798): the cap check compares with the lower of the running budget
/// and the file's, and `starter.set_budget` warns about caps above the new
/// budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn the_cap_check_uses_the_lower_budget_and_set_budget_warns_of_caps_above_it() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-d8-b"), scratch("starter-d8-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", false).await;
    let h = daemon.handle();
    let issue = |starter: Value| {
        let (b_dir, a_id) = (b_dir.clone(), a_id.clone());
        async move {
            let spec = json!({"modes": [2], "starter": starter, "expect_new": true});
            let CommandOutcome::Done(v) = submit_command(
                &b_dir,
                &json!({"op": "grant.issue", "peer": a_id, "spec": spec}),
                T,
            )
            .await
            .unwrap() else {
                panic!("queued")
            };
            v
        }
    };
    // A temporary raise to 10 on a file of 2.00: a cap of 5 would never run
    // after the next start, so it is refused now.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "10"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert!(r.get("warnings").is_none(), "no cap yet: {r}");
    let v = issue(json!({"tasks": 1, "spend_usd": "5"})).await;
    assert_eq!(v["reason"], "starter_out_of_range", "{v}");
    assert!(h.grant_for(&a_id).unwrap().is_none());
    // A cap within the file's value is fine.
    let v = issue(json!({"tasks": 1, "spend_usd": "1.50"})).await;
    assert_eq!(v["ok"], true, "{v}");
    // Lowering the budget below that cap warns; a budget above it does not.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "1"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    let w = r["warnings"].to_string();
    assert!(w.contains("1.50") && w.contains("will not run"), "{w}");
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "1.50"}),
    );
    assert!(r.get("warnings").is_none(), "{r}");
    // Above the file's 2.00 the file's value is the one that holds later:
    // 1.50 is under it, so still no warning; zero pauses and warns of nothing.
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "10"}),
    );
    assert!(r.get("warnings").is_none(), "{r}");
    let r = starter_op(
        &h,
        &json!({"op": "starter.set_budget", "daily_budget_usd": "0"}),
    );
    assert!(r.get("warnings").is_none(), "{r}");
    let _ = b;
    daemon.shutdown().await;
}

/// A set-aside of the connector audit file that stopped part way is
/// finished by the next write, from each state a failure can leave, and
/// never loses the link to the earlier file (R-04); a taken set-aside name
/// refuses the write and leaves the file where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn an_interrupted_restart_of_the_connector_file_is_finished() {
    use batonly_connector::audit::{
        AuditEvent, AuditLog, CONNECTOR_LOG_FILE, CONNECTOR_LOG_ID, RestartCause,
    };
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-rstart-b"), scratch("starter-rstart-a"));
    let (_b, _a) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", false).await;
    let h = daemon.handle();
    let cdir = b_dir.join("connector");
    let file = batonly_connector::audit::connector_log_path(&cdir);
    let id: Uuid7 = CONNECTOR_LOG_ID.parse().unwrap();
    let store = h.orchestrator().store();
    let pause = || {
        let r = starter_op(&h, &json!({"op": "starter.pause"}));
        assert_eq!(r["audited"], true, "{r}");
        r
    };
    let plan_for = |name: &str| {
        let head = store.audit_head(&id).unwrap();
        AuditEvent::LogRestarted {
            set_aside: Some(format!("{CONNECTOR_LOG_FILE}.set-aside-{name}")),
            failed_attempts: 1,
            cause: RestartCause::ChainMismatch,
            prior_head: head,
            set_aside_sha256: batonly_connector::audit::file_sha256(&file),
        }
    };
    let damage = || {
        let t = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, t.replacen("\"pause\"", "\"resume\"", 1)).unwrap();
    };
    let verified = || {
        let c = batonly_connector::daemon::inspect::connector_audit(&b_dir).unwrap();
        let check = c.check.unwrap();
        assert!(check.problem.is_none());
        assert!(
            batonly_connector::daemon::inspect::connector_anchor_problems(
                &check.records,
                c.head.as_ref()
            )
            .is_empty()
        );
        assert!(!batonly_connector::audit::restart_plan_path(&file).exists());
    };
    pause();

    // 1. The plan is written and marked; nothing has moved.
    damage();
    let plan = plan_for("1");
    batonly_connector::audit::write_restart_plan(&file, &plan).unwrap();
    store.mark_audit_restart(&id).unwrap();
    let r = pause();
    assert!(r["warning"].as_str().unwrap().contains("finished"), "{r}");
    assert_eq!(connector_audit_kinds(&b_dir), ["log_restarted", "pause"]);
    assert!(
        cdir.join(format!("{CONNECTOR_LOG_FILE}.set-aside-1"))
            .exists()
    );
    verified();

    // 2. The earlier file is moved, the head not yet replaced, no new file.
    damage();
    let plan = plan_for("2");
    batonly_connector::audit::write_restart_plan(&file, &plan).unwrap();
    store.mark_audit_restart(&id).unwrap();
    std::fs::rename(
        &file,
        cdir.join(format!("{CONNECTOR_LOG_FILE}.set-aside-2")),
    )
    .unwrap();
    pause();
    assert_eq!(connector_audit_kinds(&b_dir), ["log_restarted", "pause"]);
    verified();

    // 3. The new file begins with the planned record; the head is the old one.
    damage();
    let plan = plan_for("3");
    batonly_connector::audit::write_restart_plan(&file, &plan).unwrap();
    store.mark_audit_restart(&id).unwrap();
    let aside3 = cdir.join(format!("{CONNECTOR_LOG_FILE}.set-aside-3"));
    std::fs::rename(&file, &aside3).unwrap();
    {
        let mut log = AuditLog::open(&file, &id, None).unwrap();
        log.append(Timestamp::now(), plan).unwrap();
    }
    pause();
    assert_eq!(connector_audit_kinds(&b_dir), ["log_restarted", "pause"]);
    verified();
    assert!(aside3.exists());

    // 4. The planned set-aside name is taken: the write is refused (a
    // resume fails closed), the file stays where it is and nothing moves.
    damage();
    let plan = plan_for("4");
    batonly_connector::audit::write_restart_plan(&file, &plan).unwrap();
    store.mark_audit_restart(&id).unwrap();
    let taken = cdir.join(format!("{CONNECTOR_LOG_FILE}.set-aside-4"));
    std::fs::write(&taken, b"x").unwrap();
    let before = std::fs::read(&file).unwrap();
    let r = starter_op(&h, &json!({"op": "starter.resume"}));
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("name is taken"),
        "{r}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before, "nothing moved");
    assert_eq!(std::fs::read(&taken).unwrap(), b"x", "nothing replaced");
    std::fs::remove_file(&taken).unwrap();
    // Free again: the same plan is finished.
    pause();
    verified();
    daemon.shutdown().await;
}

/// The failures between a reset's entries: an intent that cannot be written
/// in the grant's log refuses the reset; a store error on the second of two
/// agents says what was reset before it and no entry claims the second; a
/// grant gone between intent and result sends the result to the connector
/// file (and the reply warns when that cannot be written either).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn reset_entries_follow_the_failures_between_them() {
    use batonly_connector::audit::AuditEvent;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("starter-rfail-b"), scratch("starter-rfail-a"));
    let (b, a1) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_with_starter_budget(&b_dir, &fake, Duration::ZERO, "2.00", false).await;
    let h = daemon.handle();
    let g = issue_with_free_tasks(&h, &a1, &a_dir, &b).await;
    let g = h
        .orchestrator()
        .store()
        .grant(&g.grant_id)
        .unwrap()
        .unwrap();
    let _t = reserve_a_starter_unit(&h, &a1, &g).await;
    let rid = h
        .orchestrator()
        .store()
        .requester_for_device(&a1)
        .unwrap()
        .unwrap()
        .to_string();
    let conn = rusqlite::Connection::open(b_dir.join("connector").join("tasks.sqlite")).unwrap();
    let kinds = |h: &batonly_connector::daemon::DaemonHandle| {
        audit_of(h, &b_dir, &g)
            .into_iter()
            .filter_map(|e| match e {
                AuditEvent::StarterReset { agent_id, .. } => Some(format!("intent {agent_id}")),
                AuditEvent::StarterResetResult { agent_id, done, .. } => {
                    Some(format!("result {agent_id} {done}"))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    // An intent that cannot be written in the grant's log: refused.
    let log =
        batonly_connector::audit::log_path(&b_dir.join("connector").join("audit"), &g.grant_id);
    h.orchestrator().release_audit_log(&g.grant_id);
    let saved = log.with_extension("saved");
    std::fs::rename(&log, &saved).unwrap();
    std::fs::create_dir(&log).unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["reason"], "starter_audit_failed", "{r}");
    std::fs::remove_dir(&log).unwrap();
    std::fs::rename(&saved, &log).unwrap();
    assert!(kinds(&h).is_empty(), "nothing was written or reset");

    // A second agent with a ledger row whose reset fails in the store.
    conn.execute(
        "INSERT INTO starter_ledger (requester_id, agent_id, counted, updated_at) VALUES (?1, 'zzz', 2, 0)",
        [&rid],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_zzz BEFORE UPDATE ON starter_ledger WHEN OLD.agent_id = 'zzz'
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["reason"], "starter_store_error", "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("reset before it"),
        "{r}"
    );
    assert_eq!(
        r["reset"],
        json!([{"agent_id": "research", "counted_before": 0}])
    );
    assert_eq!(
        kinds(&h),
        [
            "intent research",
            "intent zzz",
            "result research true",
            "result zzz false"
        ]
    );
    conn.execute_batch("DROP TRIGGER no_zzz").unwrap();
    conn.execute("DELETE FROM starter_ledger WHERE agent_id = 'zzz'", [])
        .unwrap();

    // The grant goes between the intent and the result. With the connector
    // file unwritable too, the reply warns (the intent is in the grant's log).
    conn.execute_batch("CREATE TABLE grants_bak AS SELECT * FROM grants")
        .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_grant AFTER UPDATE ON starter_ledger BEGIN DELETE FROM grants; END;",
    )
    .unwrap();
    let file = batonly_connector::audit::connector_log_path(&b_dir.join("connector"));
    std::fs::create_dir(&file).unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        r["warning"]
            .as_str()
            .unwrap()
            .contains("could not be written"),
        "{r}"
    );
    std::fs::remove_dir(&file).unwrap();
    // The same, with the connector file writable: the result goes there
    // (N-02), and a reset whose result is in the connector file is "done".
    conn.execute_batch("INSERT INTO grants SELECT * FROM grants_bak")
        .unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(r.get("warning").is_none(), "{r}");
    assert_eq!(connector_audit_kinds(&b_dir), ["reset_done"], "{r}");
    // A connector file that does not verify, met by that write: it is set
    // aside and the reset's reply says so (D-02).
    conn.execute_batch(
        "INSERT INTO grants SELECT * FROM grants_bak WHERE NOT EXISTS (SELECT 1 FROM grants)",
    )
    .unwrap();
    std::fs::write(&file, b"not a record\n").unwrap();
    let r = starter_op(&h, &json!({"op": "starter.reset", "requester_id": rid}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        r["warning"]
            .as_str()
            .unwrap()
            .contains("a new one was started"),
        "{r}"
    );
    assert_eq!(
        connector_audit_kinds(&b_dir),
        ["log_restarted", "reset_done"],
        "{r}"
    );
    conn.execute_batch("DROP TRIGGER no_grant").unwrap();
    daemon.shutdown().await;
}

// ---------- the daemon's loops survive a panic (#289 PR 1) ----------

/// [`start_b_acting`] with injected faults.
async fn start_b_faulty(
    b_dir: &Path,
    fake: &FakeAdapter,
    act: bool,
    faults: &Arc<batonly_connector::daemon::supervise::Faults>,
) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.act_on_inbox = act;
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.faults = Some(Arc::clone(faults));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    assert!(d.wait_connected(T).await, "daemon connected");
    d
}

/// A panic in the handler of an inbox row does not end the inbox loop. A row
/// that panics three times is set aside (finished, counted, nothing sent),
/// and the next row is handled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panic_in_dispatch_does_not_end_the_inbox_and_a_poisoned_row_is_set_aside() {
    use batonly_connector::daemon::supervise::{self, Faults};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-poison-b"), scratch("panic-poison-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.panic_dispatch("peer.ping", 3);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);

    let ping = seal_to(&a_key, &b, &b_enc, 10_000, "peer.ping", json!({}));
    assert_eq!(h.receive_envelope(&ping), ReceiveOutcome::Accepted);
    until_b("the ping set aside", || h.health().poisoned == 1).await;
    until_b("its row finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert!(
        h.wire().meta_prefixed("inbox/tries/").unwrap().is_empty(),
        "the attempt count is gone with the row"
    );

    // The loop is still there: the next row is read and acted on.
    let remove = seal_to(&a_key, &b, &b_enc, 10_001, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    until_b("A unpaired", || revoked(&h, &a_id)).await;
    let health = h.health();
    assert_eq!((health.restarts, health.poisoned), (0, 1), "{health:?}");
    assert!(health.down.is_empty());
    // The record names the kind and the device, not content.
    assert_eq!(
        health.set_aside,
        [supervise::SetAside {
            kind: "peer.ping".into(),
            device: a_id.to_string()
        }]
    );
    drop(h);
    daemon.shutdown().await;

    // What the doctor and the activity view read, with no daemon running:
    // the set-aside row stays reported, the run's restarts do not.
    let after = supervise::health(&b_dir).unwrap();
    assert_eq!((after.restarts, after.poisoned), (0, 1), "{after:?}");
    let line = after.line().unwrap();
    assert!(line.contains("1 inbox row"), "{line}");
    assert!(
        line.contains(&format!("peer.ping from {a_id}")),
        "the line names the device: {line}"
    );
}

/// A `pair.remove` is not finished on its first panic: it is tried again
/// and then applied (an unpairing A cannot send twice is not lost).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pair_remove_that_panics_once_is_retried_and_applied() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-retry-b"), scratch("panic-retry-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    until_b("A unpaired", || revoked(&h, &a_id)).await;
    until_b("the row finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert!(DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none());
    assert_eq!(h.health().poisoned, 0, "retried, not set aside");
    assert!(h.wire().meta_prefixed("inbox/tries/").unwrap().is_empty());
    daemon.shutdown().await;
}

/// The attempt count is durable: a row that panicked twice before a restart
/// is set aside by its next panic, not given three more tries (it would
/// otherwise panic at every start for ever).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_attempt_count_of_a_row_survives_a_restart() {
    use batonly_connector::daemon::supervise::{Faults, tries_key};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-count-b"), scratch("panic-count-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    let n = h.wire().pending_inbox().unwrap()[0].n;
    // Two panics in an earlier run.
    h.wire().set_meta(&tries_key(n), "2").unwrap();
    drop(h);
    daemon.shutdown().await;

    let faults = Faults::new();
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the row set aside", || h.health().poisoned == 1).await;
    until_b("its row finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert!(!revoked(&h, &a_id), "set aside, not applied");
    assert_eq!(h.health().set_aside[0].kind, "pair.remove");
    assert_eq!(h.health().set_aside[0].device, a_id.to_string());
    // B can still unpair by hand; the record of an unpairing is kept while
    // the device is paired, however long ago (not the 7 days of the rest).
    // B clears it with `batonly connector clear-set-aside`.
    let out = submit_command(
        &b_dir,
        &json!({"op": batonly_connector::daemon::supervise::OP_CLEAR_SET_ASIDE}),
        T,
    )
    .await
    .unwrap();
    assert!(
        matches!(&out, CommandOutcome::Done(v) if v["cleared"] == 1),
        "{out:?}"
    );
    assert_eq!(h.health().poisoned, 0);
    daemon.shutdown().await;
}

/// A loop task that dies (the ticker, the inbox, the command loop) is
/// restarted; the daemon is not ready while it is down; and the restarted
/// inbox acts on what waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_loop_is_restarted_and_readiness_follows() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-loops-b"), scratch("panic-loops-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();

    // The ticker.
    faults.hold_restarts(true);
    faults.panic_task("ticker", 1);
    assert!(daemon.wait_not_ready(T).await, "not ready with no ticker");
    let down = h.health();
    assert_eq!(
        (down.restarts, down.down.as_slice()),
        (1, ["ticker".to_owned()].as_slice())
    );
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await, "ready again");
    assert!(h.health().down.is_empty());

    // The command loop.
    faults.hold_restarts(true);
    faults.panic_task("commands", 1);
    assert!(daemon.wait_not_ready(T).await);
    assert_eq!(h.health().down, ["commands"]);
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await);
    let out = submit_command(&b_dir, &json!({"op": "grant.list"}), T)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandOutcome::Done(_)),
        "the restarted command loop answers: {out:?}"
    );

    // The relay loop: its connection goes, and comes back on the restart
    // (the slot receiver is taken again). A grant sent wakes the loop.
    faults.hold_restarts(true);
    faults.panic_task("relay", 1);
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    assert!(daemon.wait_not_ready(T).await);
    assert_eq!(h.health().down, ["relay"]);
    assert!(
        daemon.wait_disconnected(T).await,
        "not connected while down"
    );
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await);
    assert!(daemon.wait_connected(T).await, "reconnected");

    // The inbox: the row that arrives while it is down waits, and is acted
    // on once it is back. The row is committed only once the inbox is seen
    // down: committed before, the old executor's dispatcher (its own poll)
    // may act on it before the panic stops it (the red tip of 16 Dec).
    faults.hold_restarts(true);
    faults.panic_task("inbox", 1);
    assert!(daemon.wait_not_ready(T).await);
    assert_eq!(h.health().down, ["inbox"]);
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    assert!(
        !revoked(&h, &a_id),
        "nothing acts on it while the loop is down"
    );
    assert_eq!(h.wire().pending_inbox().unwrap().len(), 1);
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await);
    until_b("the waiting row acted on", || revoked(&h, &a_id)).await;
    let health = h.health();
    assert_eq!((health.restarts, health.poisoned), (4, 0), "{health:?}");
    assert!(health.down.is_empty());
    daemon.shutdown().await;
}

/// Shutdown joins every supervisor, also while a task is down and waiting
/// for its restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_joins_every_task_also_one_that_is_down() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-stop-b"), scratch("panic-stop-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    faults.hold_restarts(true);
    faults.panic_task("ticker", 1);
    assert!(daemon.wait_not_ready(T).await);
    tokio::time::timeout(Duration::from_secs(20), daemon.shutdown())
        .await
        .expect("shutdown returned with a task down");
}

/// Step 1 of a revocation of `a_id`'s grant and nothing after it (as after
/// a store, audit or signing failure part way): only a pass of the safety
/// steps finishes it.
fn begin_stuck_revocation(
    h: &batonly_connector::daemon::DaemonHandle,
    b_dir: &Path,
    a_id: &DeviceId,
) {
    let g = h.grant_for(a_id).unwrap().unwrap();
    let mut revoked = g.clone();
    revoked.status = GrantStatus::Revoked;
    revoked.revision += 1;
    let (b_ident, _) = DataDir::new(b_dir).identity(Timestamp::now()).unwrap();
    let revoked = revoked.sign(b_ident.device.signing_key()).unwrap();
    h.orchestrator()
        .store()
        .begin_revocation(&revoked, "stuck")
        .unwrap();
}

fn forgotten(b_dir: &Path, id: &DeviceId) -> bool {
    DataDir::new(b_dir).load_peer(id).unwrap().is_none()
}

/// #289 PR 6a: a ticker pass that hangs (here: held before its
/// runtime-calling `orch.tick()`) does not hold up the finishing of a
/// revocation left part way, nor the end of an unpairing by B's user: the
/// safety task does both while the ticker is parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hung_ticker_does_not_hold_up_revocations_and_unpairings() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (
        scratch("safety-hung-b"),
        scratch("safety-hung-a"),
        scratch("safety-hung-c"),
    );
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.hold_ticker(true);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the ticker parked", || faults.ticker_parked()).await;
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    begin_stuck_revocation(&h, &b_dir, &a_id);
    assert!(h.record_unpairing(&c_id).unwrap());
    until_b("the revocation finished", || {
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
    })
    .await;
    until_b("the unpairing finished", || forgotten(&b_dir, &c_id)).await;
    assert!(faults.ticker_parked(), "the ticker never ran meanwhile");
    assert_eq!(h.ticks(), 0, "no tick pass completed");
    assert!(h.safety_ticks() >= 1);
    daemon.shutdown().await;
}

/// #289 PR 6a: a ticker that is down (it panicked, and its restart waits)
/// does not stop the end of an unpairing either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_ticker_does_not_stop_an_unpairing_resume() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("safety-dead-b"), scratch("safety-dead-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    faults.hold_restarts(true);
    faults.panic_task("ticker", 1);
    assert!(daemon.wait_not_ready(T).await, "not ready with no ticker");
    assert_eq!(h.health().down, ["ticker"]);
    assert!(h.record_unpairing(&a_id).unwrap());
    until_b("the unpairing finished", || forgotten(&b_dir, &a_id)).await;
    assert_eq!(h.health().down, ["ticker"], "the ticker is still down");
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await);
    daemon.shutdown().await;
}

/// #289 PR 6a: the safety task is supervised like the others: a panic in
/// it is logged and counted, the daemon is not ready while it is down, it
/// restarts, and the restarted task finishes an unpairing, which the ticker
/// (running meanwhile) cannot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_safety_task_is_restarted_and_readiness_follows() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("safety-restart-b"), scratch("safety-restart-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    faults.hold_restarts(true);
    faults.panic_task("safety", 1);
    assert!(
        daemon.wait_not_ready(T).await,
        "not ready with no safety task"
    );
    let down = h.health();
    assert_eq!(
        (down.restarts, down.down.as_slice()),
        (1, ["safety".to_owned()].as_slice())
    );
    // Nothing finishes the unpairing while it is down: the ticker runs a
    // few passes meanwhile (no step of it finishes an unpairing), and the
    // safety task has not run another pass.
    assert!(h.record_unpairing(&a_id).unwrap());
    let (passes, ticks) = (h.safety_ticks(), h.ticks());
    until_b("the ticker ran meanwhile", || h.ticks() >= ticks + 2).await;
    assert!(!forgotten(&b_dir, &a_id));
    assert_eq!(h.safety_ticks(), passes, "the safety task is down");
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await, "ready again");
    until_b("the unpairing finished", || forgotten(&b_dir, &a_id)).await;
    until_b("a pass counted", || h.safety_ticks() > passes).await;
    assert!(h.health().down.is_empty());
    daemon.shutdown().await;
}

/// #289 PR 6a: "the first passes" of a start include the safety task's.
/// With its first pass delayed (a gate), the unpairing a test records after
/// the ticker's first pass is not finished yet; `passes()` does not count
/// the first pass until both have run; released, the safety task finishes
/// it. Pins the wait the tests of the unpairing resume rely on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_passes_include_the_safety_tasks() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("safety-first-b"), scratch("safety-first-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.hold_safety(true);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the ticker's first pass", || h.ticks() >= 1).await;
    until_b("the safety task parked", || faults.safety_parked()).await;
    assert_eq!(h.passes(), 0, "the safety task has not had its first pass");
    assert!(h.record_unpairing(&a_id).unwrap());
    let ticks = h.ticks();
    until_b("more ticker passes", || h.ticks() >= ticks + 2).await;
    assert!(
        !forgotten(&b_dir, &a_id),
        "only the safety task finishes it"
    );
    faults.hold_safety(false);
    until_b("both first passes", || h.passes() >= 1).await;
    until_b("the unpairing finished", || forgotten(&b_dir, &a_id)).await;
    daemon.shutdown().await;
}

/// #289 PR 6a: a step of the safety task that panics at the top of every
/// pass does not starve the steps after it, and does not end the task (no
/// restart is counted): each step runs on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_safety_step_that_always_panics_does_not_starve_the_later_ones() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("safety-steps-b"), scratch("safety-steps-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    for step in ["safety.orch", "safety.revocations", "safety.pins"] {
        faults.panic_task(step, 1_000_000);
    }
    faults.hold_ticker(true);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    assert!(h.record_unpairing(&a_id).unwrap());
    until_b("the unpairing finished", || forgotten(&b_dir, &a_id)).await;
    let health = h.health();
    assert_eq!(health.restarts, 0, "the task never died: {health:?}");
    assert!(
        health.step_panics >= 3,
        "the panics are counted: {health:?}"
    );
    assert!(!health.is_clean());
    assert!(
        health.panicked_steps.iter().any(|s| s == "safety.pins"),
        "{health:?}"
    );
    assert!(
        h.wire()
            .meta("daemon/health")
            .unwrap()
            .unwrap()
            .contains("safety.pins"),
        "published"
    );
    assert!(health.down.is_empty());
    daemon.shutdown().await;
}

/// A counter that cannot be written does not set a row aside on its first
/// panic: the count lives in memory for the run, and the row is retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_counter_that_cannot_be_written_does_not_set_a_row_aside_at_once() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-nocount-b"), scratch("panic-nocount-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.fail_counter(true);
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    until_b("A unpaired", || revoked(&h, &a_id)).await;
    assert_eq!(h.health().poisoned, 0);
    daemon.shutdown().await;
}

/// After three set-aside rows from one device, its next panicking row is
/// set aside on the first panic (one run, not three).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_rows_keep_panicking_is_cut_to_one_try() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-repeat-b"), scratch("panic-repeat-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    // Three rows use three tries each (9); the fourth gets one (the tenth),
    // so with three tries it would panic once and then succeed.
    faults.panic_dispatch("peer.ping", 10);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    for (i, want) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
        let ping = seal_to(&a_key, &b, &b_enc, 10_000 + i, "peer.ping", json!({}));
        assert_eq!(h.receive_envelope(&ping), ReceiveOutcome::Accepted);
        until_b("the ping set aside", || h.health().poisoned == want).await;
    }
    daemon.shutdown().await;
}

/// A set-aside `a2a.request` is answered with the small error, so A does
/// not wait for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_set_aside_request_is_answered_with_a_connector_fault() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-answer-b"), scratch("panic-answer-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.panic_dispatch("a2a.request", 3);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let before = sealed_to(&h, &a_id, "a2a.response").len();
    let req = seal_to(
        &a_key,
        &b,
        &b_enc,
        10_000,
        "a2a.request",
        json!({"rpc": {"jsonrpc": "2.0", "id": 7, "method": "GetTask", "params": {"id": "x"}}}),
    );
    assert_eq!(h.receive_envelope(&req), ReceiveOutcome::Accepted);
    until_b("the request set aside", || h.health().poisoned == 1).await;
    until_b("A answered", || {
        sealed_to(&h, &a_id, "a2a.response").len() == before + 1
    })
    .await;
    daemon.shutdown().await;
}

/// A stop during a row's retry keeps the row and its count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_a_rows_retry_keeps_the_row_and_its_count() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-stopretry-b"), scratch("panic-stopretry-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    faults.hold_retries(true);
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    until_b("the first panic counted", || {
        h.wire().meta_prefixed("inbox/tries/").unwrap().len() == 1
    })
    .await;
    daemon.shutdown().await;
    assert_eq!(h.wire().pending_inbox().unwrap().len(), 1, "row kept");
    assert_eq!(
        h.wire().meta_prefixed("inbox/tries/").unwrap()[0].1,
        "1",
        "count kept"
    );
    assert!(!revoked(&h, &a_id));
}

/// A set-aside unpairing is kept while the device is paired, also across a
/// restart (a pin not loaded is never "not paired"), and is gone once B has
/// unpaired the device (`batonly pair remove`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_set_aside_unpairing_is_kept_while_paired_and_gone_after_pair_remove() {
    use batonly_connector::daemon::supervise::{self, Faults, tries_key};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-keep-b"), scratch("panic-keep-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    let n = h.wire().pending_inbox().unwrap()[0].n;
    h.wire().set_meta(&tries_key(n), "2").unwrap();
    drop(h);
    daemon.shutdown().await;
    let faults = Faults::new();
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the row set aside", || h.health().poisoned == 1).await;
    drop(h);
    daemon.shutdown().await;
    // Stopped: the record is read from the store, filtered by the pin.
    let kept = supervise::health(&b_dir).unwrap();
    assert_eq!(kept.set_aside.len(), 1, "{kept:?}");
    // A restart keeps it too, the device still being paired.
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let h = daemon.handle();
    assert_eq!(h.health().poisoned, 1, "kept across a restart");
    // B unpairs the device by hand: the record goes at the next look.
    let pinned = DataDir::new(&b_dir).load_peer(&a_id).unwrap();
    let out = submit_command(
        &b_dir,
        &batonly_connector::daemon::unpair_command(&a_id, pinned.as_ref()),
        T,
    )
    .await
    .unwrap();
    assert!(matches!(out, CommandOutcome::Done(_)), "{out:?}");
    // Deleted when the unpairing finished, not at the next start: pairing
    // the same device again before a restart must not show the old record.
    assert!(
        h.wire()
            .meta_prefixed("inbox/poisoned/")
            .unwrap()
            .is_empty(),
        "the record went with the unpairing"
    );
    assert_eq!(h.health().poisoned, 0);
    drop(h);
    daemon.shutdown().await;
    assert!(DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none());
    assert_eq!(supervise::health(&b_dir).unwrap().poisoned, 0);
    // No peer is left, so the daemon has no relay to connect to.
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.act_on_inbox = false;
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await);
    assert_eq!(daemon.handle().health().poisoned, 0, "cleaned at start");
    daemon.shutdown().await;
}

/// A pin file that does not parse is "not known", never "not paired": the
/// set-aside unpairing stays listed, and a restart keeps it (the check
/// the filter and the start-up cleanup make is the pin file being gone).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_set_aside_unpairing_is_kept_when_its_pin_file_does_not_parse() {
    use batonly_connector::daemon::supervise::{self, Faults, tries_key};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("panic-badpin-b"), scratch("panic-badpin-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    let n = h.wire().pending_inbox().unwrap()[0].n;
    h.wire().set_meta(&tries_key(n), "2").unwrap();
    drop(h);
    daemon.shutdown().await;
    let faults = Faults::new();
    faults.panic_dispatch("pair.remove", 1);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the row set aside", || h.health().poisoned == 1).await;
    drop(h);
    daemon.shutdown().await;

    // The pin file is overwritten with text that is not a pin.
    let pin = b_dir.join("peers").join(format!("{a_id}.json"));
    std::fs::write(&pin, "this is not json {").unwrap();
    let listed = supervise::health(&b_dir).unwrap();
    assert_eq!(listed.set_aside.len(), 1, "still listed: {listed:?}");
    assert_eq!(listed.poisoned, 1);
    // A restart keeps it: the cleanup deletes only when the file is gone.
    // (No pin loads, so there is no relay to connect to: ready is enough.)
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake.clone()));
    o.act_on_inbox = false;
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await);
    assert_eq!(
        daemon.handle().health().poisoned,
        1,
        "kept across a restart"
    );
    daemon.shutdown().await;
    assert_eq!(supervise::health(&b_dir).unwrap().poisoned, 1);
    // With the file gone it is no longer paired: the record goes.
    std::fs::remove_file(&pin).unwrap();
    assert_eq!(supervise::health(&b_dir).unwrap().poisoned, 0);
}

// ---------- the inbox lanes (#289 PR 3b) ----------

/// B's tasks, as the store has them.
fn tasks_of_b(h: &batonly_connector::daemon::DaemonHandle) -> usize {
    h.orchestrator().store().open_tasks().unwrap().len()
        + h.orchestrator()
            .store()
            .tasks_in_states(&[
                batonly_core::a2a::TaskState::Canceled,
                batonly_core::a2a::TaskState::Rejected,
                batonly_core::a2a::TaskState::Completed,
                batonly_core::a2a::TaskState::Failed,
            ])
            .unwrap()
            .len()
}

/// The row number of the unfinished `SendMessage` with this message ID.
fn row_of_message(h: &batonly_connector::daemon::DaemonHandle, message_id: &str) -> Option<i64> {
    h.wire()
        .pending_inbox()
        .unwrap()
        .iter()
        .find(|r| {
            Value::Object(r.body.clone()).pointer("/rpc/params/message/messageId")
                == Some(&json!(message_id))
        })
        .map(|r| r.n)
}

/// A `SendMessage` envelope under `grant_id` with its own message ID,
/// optionally carrying a Mode 2 key (which B holds in memory, not on disk).
fn queued_send(
    a_key: &batonly_core::crypto::DeviceKey,
    b: &DeviceId,
    b_enc: &[u8; 32],
    seq: u64,
    grant_id: &str,
    message_id: &str,
    key: Option<&str>,
) -> Value {
    let mut body = send_message_body(&format!("rpc-{seq}"), grant_id);
    body["rpc"]["params"]["message"]["messageId"] = json!(message_id);
    if let Some(k) = key {
        body["task"]["credential"] = json!({"api_key": k});
    }
    seal_to(a_key, b, b_enc, seq, "a2a.request", body)
}

/// The inbox's lane executor losing its dispatcher and fast worker is seen
/// by the supervisor: not ready meanwhile, restarted, and the row that
/// arrived meanwhile is acted on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_supervisor_restarts_the_inbox_when_the_lane_executor_loses_a_worker() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-health-b"), scratch("lane-health-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    faults.hold_restarts(true);
    faults.panic_task("inbox_lanes", 1);
    assert!(daemon.wait_not_ready(T).await, "not ready with no workers");
    assert_eq!(h.health().down, ["inbox"]);
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!revoked(&h, &a_id), "nothing acts on it while down");
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await);
    until_b("the row acted on", || revoked(&h, &a_id)).await;
    assert_eq!(h.health().restarts, 1);
    daemon.shutdown().await;
}

/// Every kind of row is replay-safe: with the first finish of every row
/// skipped (a crash between the handler and the finish), each handler runs
/// twice and nothing is done twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaying_every_kind_of_row_does_nothing_twice() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-replay-b"), scratch("lane-replay-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::complete_text("Done."));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, false, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let rpc = |method: &str, id: &str, params: Value| {
        json!({
            "a2a_version": "1.0",
            "extensions": ["https://batonly.ai/ext/task/v1"],
            "rpc": {"jsonrpc": "2.0", "id": id, "method": method, "params": params}
        })
    };
    let st = a_current_key(&a_dir);
    let nonce = |c: char| c.to_string().repeat(43);
    let mut send_body = send_message_body("rpc-send", &grant);
    send_body["rpc"]["params"]["message"]["messageId"] = json!("replay-message");
    let sent: Vec<(&str, Value)> = vec![
        ("peer.ping", json!({})),
        ("card.list", json!({})),
        ("peer.pong", json!({})),
        (
            "envelope.error",
            json!({"ref": "x", "code": "replay", "detail": "d"}),
        ),
        ("identity.update", json!({"enc_key": st.to_value()})),
        ("a2a.request", send_body),
        ("a2a.request", rpc("ListTasks", "rpc-list", json!({}))),
        (
            "a2a.request",
            rpc("GetTask", "rpc-get", json!({"id": "nothing"})),
        ),
        (
            "a2a.request",
            rpc("CancelTask", "rpc-cancel", json!({"id": "nothing"})),
        ),
        (
            "credential.provide",
            json!({"task_id": "nothing", "credential": {"api_key": "sk-x"}}),
        ),
        ("tunnel.offer", json!({"task_id": "t", "tunnel_id": "u"})),
        (
            "tunnel.close",
            json!({"task_id": "t", "tunnel_id": "u", "reason": "task_ended"}),
        ),
        ("pair.verify.request", json!({"nonce": nonce('a')})),
        ("pair.verify.nonce", json!({"nonce": nonce('b')})),
        ("pair.verify.reveal", json!({"nonce": nonce('c')})),
        ("pair.verify.result", json!({"nonce": nonce('d')})),
        ("identity.update", json!({"rotate": {"not": "a statement"}})),
    ];
    let requests = 4;
    for (n, (kind, body)) in sent.iter().enumerate() {
        let env = seal_to(&a_key, &b, &b_enc, 10_000 + n as u64, kind, body.clone());
        assert_eq!(h.receive_envelope(&env), ReceiveOutcome::Accepted, "{kind}");
    }
    let rows = h.wire().pending_inbox().unwrap().len();
    assert_eq!(rows, sent.len());
    drop(h);
    daemon.kill().await;

    // A new daemon acts on the rows, and every row's first finish is lost.
    faults.skip_first_finishes(true);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("every row acted on twice and finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    let count = |kind: &str| {
        h.wire()
            .sent_kinds(&a_id)
            .unwrap()
            .iter()
            .filter(|k| *k == kind)
            .count()
    };
    // A replayed ping may seal a second pong (the handler has always done
    // so): harmless, a pong is never acted on, and the reaction budget
    // bounds them.
    assert!(
        (1..=2).contains(&count("peer.pong")),
        "{} pongs",
        count("peer.pong")
    );
    // A replayed request is answered again (the handler has always done
    // so; it queues each answer under a new message): no request goes
    // without an answer and none gets more than two.
    assert!(
        (requests..=2 * requests).contains(&count("a2a.response")),
        "{} answers to {requests} requests",
        count("a2a.response")
    );
    assert_eq!(tasks_of_b(&h), 1, "one task for the one SendMessage");
    // The start reaches the adapter asynchronously after the inbox row has
    // finished, so wait for it; then a short bounded settle, so that a second
    // start (a replay that is not deduplicated) would have landed too. The
    // exact-one assertion stays.
    until_b("the task's start reaches the adapter", || {
        !fake.submissions().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fake.submissions().len(), 1, "started once");
    daemon.shutdown().await;
}

/// An unpairing replayed after a crash between its handler and its finish
/// unpairs once: one revocation in the audit log, the pin gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaying_an_unpairing_unpairs_once() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-replay-rm-b"), scratch("lane-replay-rm-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_faulty(&b_dir, &fake, false, &faults).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let remove = seal_to(&a_key, &b, &b_enc, 10_000, "pair.remove", json!({}));
    assert_eq!(h.receive_envelope(&remove), ReceiveOutcome::Accepted);
    drop(h);
    daemon.kill().await;

    faults.skip_first_finishes(true);
    let daemon = start_b_faulty(&b_dir, &fake, true, &faults).await;
    let h = daemon.handle();
    until_b("the unpairing acted on", || revoked(&h, &a_id)).await;
    until_b("its row finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    until_b("the pin gone", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    assert_eq!(audited_revocations(&h, &b_dir, &grant).len(), 1);
    assert_eq!(h.health().poisoned, 0);
    daemon.shutdown().await;
}

// ---- the inbox lanes, with the slow lane held inside the inbox item ----
//
// A start held in the runtime's `submit` does not hold a device's slow
// lane: after the task is inserted the item and the 100 ms tick race to
// start it, and when the tick wins the item ends. These tests hold the item
// itself, at a point only the inbox item reaches (`Faults::hold_slow_items_of`),
// and check that the lane really is held.

type Lanes = Arc<batonly_connector::daemon::supervise::Faults>;

/// B with faults, one or several requesters.
async fn start_b_lanes(b_dir: &Path, fake: &FakeAdapter, faults: &Lanes, multiple: bool) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.faults = Some(Arc::clone(faults));
    o.sharing.multiple_requesters = multiple;
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    d
}

/// A `CancelTask` envelope for `task_id`.
fn cancel_env(
    a_key: &batonly_core::crypto::DeviceKey,
    b: &DeviceId,
    b_enc: &[u8; 32],
    seq: u64,
    task_id: &str,
) -> Value {
    let body = json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {"jsonrpc": "2.0", "id": format!("cancel-{seq}"), "method": "CancelTask",
                "params": {"id": task_id}}
    });
    seal_to(a_key, b, b_enc, seq, "a2a.request", body)
}

fn deliver(h: &batonly_connector::daemon::DaemonHandle, env: &Value) {
    assert_eq!(h.receive_envelope(env), ReceiveOutcome::Accepted);
}

/// How many `a2a.response`s B sealed for `peer`.
fn answers_to(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> usize {
    h.wire()
        .sent_kinds(peer)
        .unwrap()
        .iter()
        .filter(|k| *k == "a2a.response")
        .count()
}

/// The slow lane of `peer` is held: an item waits at the gate, and a row
/// sent behind it stays unfinished and not acted on.
async fn assert_lane_held(
    h: &batonly_connector::daemon::DaemonHandle,
    faults: &Lanes,
    held: usize,
    behind: &str,
) {
    until_b("an item at the gate", || faults.slow_items_held() == held).await;
    let n = row_of_message(h, behind).expect("the row behind is stored");
    until_b("the row behind seen", || h.inbox_row_seen(n)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(row_of_message(h, behind).is_some(), "the row behind waits");
    assert_eq!(faults.slow_items_held(), held, "still held");
}

/// A cancel from a device is acted on while that device's slow lane is
/// held: it takes the fast lane, behind nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_is_acted_on_while_the_slow_lane_of_the_same_device_is_held() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-cancel-b"), scratch("lane-cancel-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);

    // A task that runs.
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_001, &grant, "first", None),
    );
    until_b("the first task", || tasks_of_b(&h) == 1).await;
    let task_id = h.orchestrator().store().open_tasks().unwrap()[0]
        .task_id
        .clone();

    // The device's slow lane is held by another message.
    faults.hold_slow_items_of(Some(&a_id.to_string()));
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_002, &grant, "held", None),
    );
    until_b("an item at the gate", || faults.slow_items_held() == 1).await;
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_003, &grant, "behind", None),
    );
    assert_lane_held(&h, &faults, 1, "behind").await;

    // The cancel of the first task is acted on all the same.
    deliver(&h, &cancel_env(&a_key, &b, &b_enc, 10_004, &task_id));
    until_b("the task canceled", || {
        canceled_reasons(&h) == ["canceled_by_requester"]
    })
    .await;
    assert_eq!(faults.slow_items_held(), 1, "the lane was held throughout");
    assert!(row_of_message(&h, "behind").is_some());

    faults.hold_slow_items_of(None);
    until_b("all acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    daemon.shutdown().await;
}

/// A device that fills its queue is refused in constant time with the
/// small busy answer and whatever B held for each refused row is dropped; a
/// key change from it is never dropped: it waits, and is acted on when
/// there is room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_queue_refuses_requests_and_drops_their_keys_but_never_a_key_change() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-flood-b"), scratch("lane-flood-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);

    // One item holds the lane. Nothing else answers while it does, so every
    // answer B seals below is a busy answer.
    faults.hold_slow_items_of(Some(&a_id.to_string()));
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_001, &grant, "holder", None),
    );
    until_b("an item at the gate", || faults.slow_items_held() == 1).await;
    assert_eq!(answers_to(&h, &a_id), 0);

    // Twenty-two more, each with a key B holds in memory: sixteen wait, six
    // do not fit.
    let mut seq = 10_001;
    for i in 0..22 {
        seq += 1;
        let env = queued_send(
            &a_key,
            &b,
            &b_enc,
            seq,
            &grant,
            &format!("queued-{i}"),
            Some("sk-queued-key"),
        );
        deliver(&h, &env);
    }
    until_b("six busy answers", || answers_to(&h, &a_id) == 6).await;
    until_b("sixteen keys kept, six dropped", || {
        h.held_key_count() == 16
    })
    .await;
    assert_eq!(faults.slow_items_held(), 1, "the lane is held");
    // A key change does not fit either, and is not dropped: it waits.
    seq += 1;
    let st = a_current_key(&a_dir);
    let env = seal_to(
        &a_key,
        &b,
        &b_enc,
        seq,
        "identity.update",
        json!({"enc_key": st.to_value()}),
    );
    deliver(&h, &env);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(
        h.wire()
            .pending_inbox()
            .unwrap()
            .iter()
            .any(|r| r.kind == "identity.update"),
        "the key change is still waiting"
    );
    assert_eq!(answers_to(&h, &a_id), 6, "no answer for it, no more busy");

    // Room again: everything is acted on, the key change too.
    faults.hold_slow_items_of(None);
    until_b("all acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    until_b("no key held", || h.held_key_count() == 0).await;
    daemon.shutdown().await;
}

/// #866: a receive that panics after it took A's key into memory leaves no
/// key held, after the first caught panic and after the set-aside; the third
/// panic sets the delivery aside, `health` (what `doctor` reads) lists it,
/// and a later envelope is received normally.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receive_that_panics_drops_what_it_held_and_is_set_aside_after_three() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("recv-panic-b"), scratch("recv-panic-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    let bad = queued_send(
        &a_key,
        &b,
        &b_enc,
        20_001,
        &grant,
        "bad",
        Some("sk-bad-key"),
    );
    faults.panic_receive(3);
    assert_eq!(h.receive_envelope(&bad), ReceiveOutcome::StoreFailed);
    assert_eq!(
        h.held_key_count(),
        0,
        "the key is dropped on the first panic"
    );
    assert_eq!(h.receive_envelope(&bad), ReceiveOutcome::StoreFailed);
    assert!(matches!(
        h.receive_envelope(&bad),
        ReceiveOutcome::Dropped(_)
    ));
    assert_eq!(h.held_key_count(), 0, "and after the set-aside");
    let health = h.health();
    assert_eq!(health.poisoned, 1);
    assert!(
        health.line().unwrap().contains("a delivery (envelope"),
        "{health:?}"
    );
    // Still there after a restart.
    daemon.shutdown().await;
    let after = batonly_connector::daemon::supervise::health(&b_dir).unwrap();
    assert_eq!(after.poisoned, 1);
    // A later envelope goes through.
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    let next = queued_send(&a_key, &b, &b_enc, 20_002, &grant, "next", None);
    deliver(&h, &next);
    daemon.shutdown().await;
}

/// The point of #289: one device that holds its slow lane and fills its
/// queue delays no other device. Device Y's cancel and unpairing are acted
/// on, and B's own `grant revoke` commits, while X stays held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_devices_held_lane_delays_no_other_device_and_no_revoke() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, x_dir, y_dir) = (
        scratch("lane-two-b"),
        scratch("lane-two-x"),
        scratch("lane-two-y"),
    );
    let (b, x_id) = pair(&relay, &b_dir, &x_dir).await;
    let (_, y_id) = pair(&relay, &b_dir, &y_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, true).await;
    let h = daemon.handle();
    for p in [&x_id, &y_id] {
        let v = issue_for(&b_dir, p).await;
        assert_eq!(v["ok"], true, "{v}");
    }
    let grant_x = h.grant_for(&x_id).unwrap().unwrap().grant_id.to_string();
    let grant_y = h.grant_for(&y_id).unwrap().unwrap().grant_id.to_string();
    let (x_key, b_enc_x) = a_keys(&x_dir, &b);
    let (y_key, b_enc_y) = a_keys(&y_dir, &b);

    // Y has a task running.
    deliver(
        &h,
        &queued_send(&y_key, &b, &b_enc_y, 20_001, &grant_y, "y-first", None),
    );
    until_b("Y's task", || {
        h.orchestrator()
            .store()
            .open_tasks()
            .unwrap()
            .iter()
            .any(|t| t.requester == y_id)
    })
    .await;
    let y_task = h
        .orchestrator()
        .store()
        .open_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.requester == y_id)
        .unwrap()
        .task_id;

    // X holds its slow lane and fills its queue: sixteen wait, the rest
    // are refused.
    faults.hold_slow_items_of(Some(&x_id.to_string()));
    deliver(
        &h,
        &queued_send(&x_key, &b, &b_enc_x, 10_001, &grant_x, "x-holder", None),
    );
    until_b("X's item at the gate", || faults.slow_items_held() == 1).await;
    for i in 0..18 {
        let env = queued_send(
            &x_key,
            &b,
            &b_enc_x,
            10_002 + i,
            &grant_x,
            &format!("x-{i}"),
            None,
        );
        deliver(&h, &env);
    }
    until_b("X refused past its queue", || answers_to(&h, &x_id) == 2).await;
    assert_eq!(faults.slow_items_held(), 1);

    // Y's cancel is acted on.
    deliver(&h, &cancel_env(&y_key, &b, &b_enc_y, 20_002, &y_task));
    until_b("Y's task canceled", || {
        canceled_reasons(&h) == ["canceled_by_requester"]
    })
    .await;
    // Y's unpairing is acted on.
    let remove = seal_to(&y_key, &b, &b_enc_y, 20_003, "pair.remove", json!({}));
    deliver(&h, &remove);
    until_b("Y unpaired", || revoked(&h, &y_id)).await;
    // B's own revoke of X commits.
    h.revoke_grant(&x_id, "test").await.unwrap();
    assert!(revoked(&h, &x_id));
    assert_eq!(faults.slow_items_held(), 1, "X stayed held throughout");

    faults.hold_slow_items_of(None);
    until_b("all acted on", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    daemon.shutdown().await;
}

/// A cancel mark that would lapse while its `SendMessage` waits in the
/// queue is renewed by the dispatcher's pass, and the message, when its
/// turn comes, is born canceled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_mark_is_renewed_while_its_send_message_waits_in_the_queue() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-renew-b"), scratch("lane-renew-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    faults.hold_slow_items_of(Some(&a_id.to_string()));
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_001, &grant, "holder", None),
    );
    until_b("an item at the gate", || faults.slow_items_held() == 1).await;

    // A mark that lapses in ten seconds, for a message not yet sent (the
    // dispatcher's first pass renews at once; ten seconds is slack for a
    // slow runner).
    let mark = format!("cancel_pending/{a_id}/waiting-message");
    let soon = Timestamp::now().unix_millis() + 10_000;
    h.wire().set_meta(&mark, &soon.to_string()).unwrap();
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_002, &grant, "waiting-message", None),
    );
    assert_lane_held(&h, &faults, 1, "waiting-message").await;
    // Queued behind the held item, the pass renews the mark: ten minutes
    // from now, far past the ten seconds it had.
    until_b("the mark renewed", || {
        h.wire()
            .meta(&mark)
            .unwrap()
            .and_then(|v| v.parse::<i64>().ok())
            .is_some_and(|until| until > Timestamp::now().unix_millis() + 9 * 60_000)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(10_500)).await;
    faults.hold_slow_items_of(None);
    until_b("the waiting message born canceled", || {
        canceled_reasons(&h) == ["canceled_by_requester"]
    })
    .await;
    // The handler stores the task canceled, answers, and only then removes
    // the mark.
    until_b("the mark is used up", || {
        h.wire().meta(&mark).unwrap().is_none()
    })
    .await;
    daemon.shutdown().await;
}

/// A row that arrived under one pairing is not acted on after the device
/// was paired again: the durable pairing is checked when the item starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_row_of_a_device_paired_again_since_is_dropped() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-recheck-b"), scratch("lane-recheck-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    faults.hold_slow_items_of(Some(&a_id.to_string()));
    deliver(
        &h,
        &queued_send(
            &a_key,
            &b,
            &b_enc,
            10_001,
            &grant,
            "from-the-old-pairing",
            None,
        ),
    );
    until_b("the item at the gate", || faults.slow_items_held() == 1).await;
    // The device is paired again while the row waits.
    // (More than the five seconds of slack after the row arrived, and not
    // later than the clock: a pairing in the future is left to the handler.)
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    rewrite_record(&h, &b_dir, &a_id, |r| {
        r.paired_at = Timestamp::from_unix_millis(Timestamp::now().unix_millis() + 4_000);
    });
    faults.hold_slow_items_of(None);
    until_b("the row finished", || {
        h.wire().pending_inbox().unwrap().is_empty()
    })
    .await;
    assert_eq!(tasks_of_b(&h), 0, "the row was not acted on");
    assert!(fake.submissions().is_empty());
    daemon.shutdown().await;
}

/// Stopping the daemon does not abort a running item: it goes on past
/// `shutdown` and finishes its row, and a row left queued behind it is not
/// started and stays durable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_aborts_no_running_item_and_leaves_queued_rows_durable() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("lane-stop-b"), scratch("lane-stop-a"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.script(Behaviour::Block);
    let faults = Faults::new();
    let daemon = start_b_lanes(&b_dir, &fake, &faults, false).await;
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    let grant = h.grant_for(&a_id).unwrap().unwrap().grant_id.to_string();
    let (a_key, b_enc) = a_keys(&a_dir, &b);
    faults.hold_slow_items_of(Some(&a_id.to_string()));
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_001, &grant, "running-at-stop", None),
    );
    until_b("the item at the gate", || faults.slow_items_held() == 1).await;
    deliver(
        &h,
        &queued_send(&a_key, &b, &b_enc, 10_002, &grant, "queued-at-stop", None),
    );
    assert_lane_held(&h, &faults, 1, "queued-at-stop").await;

    daemon.shutdown().await;
    assert!(
        row_of_message(&h, "queued-at-stop").is_some(),
        "kept for the next start"
    );
    assert!(
        row_of_message(&h, "running-at-stop").is_some(),
        "still running"
    );
    // Let the running item go: it was not aborted, so it finishes its row.
    faults.hold_slow_items_of(None);
    until_b("the running item finished its row", || {
        row_of_message(&h, "running-at-stop").is_none()
    })
    .await;
    assert!(
        row_of_message(&h, "queued-at-stop").is_some(),
        "the queued row was never started"
    );
}

// ---------- the command executor (#289 PR 4a) ----------

/// B's daemon with `test.hold` commands and injected faults.
async fn start_b_commands(
    b_dir: &Path,
    fake: &FakeAdapter,
    faults: &Arc<batonly_connector::daemon::supervise::Faults>,
) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    o.faults = Some(Arc::clone(faults));
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    d
}

/// Queue a command and return its number.
fn queue_command(h: &batonly_connector::daemon::DaemonHandle, body: &Value) -> i64 {
    h.wire()
        .enqueue_command(
            &batonly_connector::daemon::with_user_confirmation(body),
            Timestamp::now(),
        )
        .unwrap()
}

fn hold(gate: &str, peer: &str) -> Value {
    json!({"op": "test.hold", "gate": gate, "peer": peer})
}

/// The CLI's marks of the commands running now: the per-command keys and
/// the oldest number.
fn running_marks(h: &batonly_connector::daemon::DaemonHandle) -> (Vec<String>, Option<String>) {
    let each = h
        .wire()
        .meta_prefixed("daemon/command_running/")
        .unwrap()
        .into_iter()
        .map(|(k, _)| k.rsplit('/').next().unwrap().to_owned())
        .collect();
    (each, h.wire().meta("daemon/command_running").unwrap())
}

async fn result_of(h: &batonly_connector::daemon::DaemonHandle, n: i64) -> Value {
    let mut result = None;
    until_b("the command answered", || {
        result = h.wire().command_result(n).unwrap();
        result.is_some()
    })
    .await;
    result.unwrap()
}

/// An urgent command is answered while both slow workers hold a command and
/// a third waits; the marks name every running command and the oldest; the
/// health value counts them; all of it clears when the gates open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_urgent_command_runs_while_both_slow_workers_are_held() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-urgent-b"), scratch("cmd-urgent-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    let (n_a, n_b, n_c) = (
        queue_command(&h, &hold("a", "peer-a")),
        queue_command(&h, &hold("b", "peer-b")),
        queue_command(&h, &hold("c", "peer-c")),
    );
    until_b("both slow workers hold a command", || {
        faults.command_log() == ["start:a", "start:b"]
            || faults.command_log() == ["start:b", "start:a"]
    })
    .await;
    // The urgent command is answered at once, behind three held ones.
    let urgent = queue_command(&h, &json!({"op": "sharing.resume"}));
    assert_eq!(result_of(&h, urgent).await["ok"], true);
    // The third waits for a worker; nothing else started.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(faults.command_log().len(), 2, "{:?}", faults.command_log());
    assert!(h.wire().command_result(n_c).unwrap().is_none());
    // The marks: one per running command, the old key the oldest.
    let (mut each, oldest) = running_marks(&h);
    each.sort();
    let mut want = vec![n_a.to_string(), n_b.to_string()];
    want.sort();
    assert_eq!(each, want, "a mark per running command");
    assert_eq!(
        oldest,
        Some(n_a.to_string()),
        "the old key: the oldest, one number"
    );
    // The health value counts what waits and runs.
    let health = h.health();
    assert_eq!(
        (health.commands_slow, health.commands_urgent),
        (3, 0),
        "{health:?}"
    );

    faults.open_command_gate("a");
    faults.open_command_gate("b");
    faults.open_command_gate("c");
    for n in [n_a, n_b, n_c] {
        assert_eq!(result_of(&h, n).await["ok"], true);
    }
    until_b("every mark cleared", || {
        running_marks(&h) == (Vec::new(), None)
    })
    .await;
    until_b("the counters cleared", || {
        let hh = h.health();
        hh.commands_slow == 0 && hh.commands_urgent == 0
    })
    .await;
    daemon.shutdown().await;
}

/// While commands run (none has ended), the old key holds the number of the
/// oldest running one: one number, as the CLI's older readers parse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_old_running_key_holds_the_oldest_number_while_commands_run() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-oldest-b"), scratch("cmd-oldest-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    let first = queue_command(&h, &hold("a", "peer-a"));
    let second = queue_command(&h, &hold("b", "peer-b"));
    until_b("both run", || faults.command_log().len() == 2).await;
    until_b("the old key names the oldest", || {
        running_marks(&h).1 == Some(first.to_string())
    })
    .await;
    assert_eq!(running_marks(&h).0.len(), 2);
    faults.open_command_gate("a");
    faults.open_command_gate("b");
    for n in [first, second] {
        assert_eq!(result_of(&h, n).await["ok"], true);
    }
    daemon.shutdown().await;
}

/// Two slow commands of one peer run in order and one at a time; another
/// peer's runs beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_commands_of_one_peer_wait_for_each_other_and_another_peer_does_not() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-order-b"), scratch("cmd-order-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    let first = queue_command(&h, &hold("a1", "peer-a"));
    let second = queue_command(&h, &hold("a2", "peer-a"));
    let other = queue_command(&h, &hold("b1", "peer-b"));
    until_b("A's first and B's command run", || {
        let log = faults.command_log();
        log.contains(&"start:a1".to_owned()) && log.contains(&"start:b1".to_owned())
    })
    .await;
    // A worker is free, yet A's second does not start.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !faults.command_log().contains(&"start:a2".to_owned()),
        "{:?}",
        faults.command_log()
    );
    faults.open_command_gate("a1");
    until_b("A's second starts after its first", || {
        faults.command_log().contains(&"start:a2".to_owned())
    })
    .await;
    let log = faults.command_log();
    let pos = |s: &str| log.iter().position(|e| e == s).unwrap();
    assert!(pos("end:a1") < pos("start:a2"), "{log:?}");
    faults.open_command_gate("a2");
    faults.open_command_gate("b1");
    for n in [first, second, other] {
        assert_eq!(result_of(&h, n).await["ok"], true);
    }
    daemon.shutdown().await;
}

/// A command loop that panics and restarts does not run a command again
/// that its predecessor is still running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_command_loop_does_not_run_a_running_command_again() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-restart-b"), scratch("cmd-restart-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    let n = queue_command(&h, &hold("g", "peer-a"));
    until_b("the command runs", || faults.command_log() == ["start:g"]).await;
    faults.panic_task("commands", 1);
    until_b("the command loop restarted", || h.health().restarts >= 1).await;
    assert!(daemon.wait_ready(T).await, "ready again");
    // Several polls of the new loop: it must not start the row again.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(faults.command_log(), ["start:g"], "run once");
    assert!(
        running_marks(&h).0.contains(&n.to_string()),
        "the running command is still marked"
    );
    faults.open_command_gate("g");
    assert_eq!(result_of(&h, n).await["ok"], true);
    assert_eq!(faults.command_log(), ["start:g", "end:g"]);
    until_b("marks cleared", || running_marks(&h) == (Vec::new(), None)).await;
    daemon.shutdown().await;
}

/// A dead command worker makes the daemon not ready; the command loop ends,
/// is restarted, and commands run again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_command_worker_makes_the_daemon_not_ready_and_is_replaced() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-worker-b"), scratch("cmd-worker-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    faults.hold_restarts(true);
    faults.panic_task("command_workers", 1);
    assert!(
        daemon.wait_not_ready(T).await,
        "not ready with a dead worker"
    );
    assert_eq!(h.health().down, ["commands"]);
    faults.hold_restarts(false);
    assert!(daemon.wait_ready(T).await, "ready again");
    // The new executor runs a command of each lane.
    let urgent = queue_command(&h, &json!({"op": "sharing.resume"}));
    assert_eq!(result_of(&h, urgent).await["ok"], true);
    let slow = queue_command(&h, &json!({"op": "test.panic"}));
    assert_eq!(result_of(&h, slow).await["ok"], false);
    daemon.shutdown().await;
}

/// A command that panics leaves no mark behind, for the CLI or the health.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicking_command_leaves_no_mark() {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-marks-b"), scratch("cmd-marks-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    let n = queue_command(&h, &json!({"op": "test.panic"}));
    let r = result_of(&h, n).await;
    assert_eq!(r["ok"], false, "{r}");
    until_b("no mark left", || running_marks(&h) == (Vec::new(), None)).await;
    daemon.shutdown().await;
}

/// The CLI's view of a queued command reads the per-command mark: a command
/// that is running but is not the oldest still shows as running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cli_sees_a_running_command_that_is_not_the_oldest() {
    use batonly_connector::daemon::supervise::Faults;
    use batonly_connector::daemon::{CommandState, submit_command_observed};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("cmd-state-b"), scratch("cmd-state-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let faults = Faults::new();
    let daemon = start_b_commands(&b_dir, &fake, &faults).await;
    let h = daemon.handle();

    // The first command is the oldest and is held; the CLI's own command
    // runs beside it.
    let _first = queue_command(&h, &hold("first", "peer-a"));
    until_b("the first runs", || faults.command_log() == ["start:first"]).await;
    let out = submit_command_observed(
        &b_dir,
        &hold("second", "peer-b"),
        Duration::from_secs(5),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        CommandOutcome::Queued(CommandState::Running),
        "queued behind nothing, and running, though not the oldest"
    );
    faults.open_command_gate("first");
    faults.open_command_gate("second");
    daemon.shutdown().await;
}

// ---------- an expired grant frees its shared agent (#409) ----------

use batonly_connector::clock::{Clock as _, ManualClock};
use batonly_connector::sharing::ExpiryState;

/// B's daemon on a clock the test moves (the grant's expiry is judged on
/// it), one requester per agent.
async fn start_b_clocked(b_dir: &Path, fake: &FakeAdapter, clock: &ManualClock) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.clock = Arc::new(clock.clone());
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    assert!(d.wait_connected(T).await, "daemon connected");
    d
}

/// A grant to `peer` that ends 60 s after the clock now (the daemon's
/// clock is the test's, so nothing waits in real time).
async fn issue_short(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId, now: Timestamp) {
    let spec = GrantSpec {
        expires_at: Some(now.plus_seconds(60)),
        ..auto_spec()
    };
    h.issue_tied(peer, &spec).await.unwrap();
}

/// Run the daemon for `n` more full passes (the tick and the safety task
/// both), so whatever the tick decides after a clock move has been decided.
async fn passes(h: &batonly_connector::daemon::DaemonHandle, n: u64) {
    let want = h.passes() + n;
    poll_until("tick passes", Duration::from_millis(10), || {
        h.passes() >= want
    })
    .await;
}

fn expiry_of(
    b_dir: &Path,
    h: &batonly_connector::daemon::DaemonHandle,
    peer: &DeviceId,
    clock: &ManualClock,
) -> Vec<(String, ExpiryState)> {
    let g = h.grant_for(peer).unwrap().unwrap();
    batonly_connector::daemon::sharing_grants_at(b_dir, clock.now())
        .unwrap()
        .expiry_states(&g)
}

/// Wait for `n` more finished passes of the expiry release (it runs on its
/// own task, so a slow clean holds no tick up).
async fn runs(h: &batonly_connector::daemon::DaemonHandle, n: u64) {
    let want = h.expiry_runs() + n;
    poll_until("expiry passes", Duration::from_millis(10), || {
        h.expiry_runs() >= want
    })
    .await;
}

/// B's clock after the grants' expiry: the release has seen it (two passes,
/// the first may have started before the clock moved).
async fn expire(h: &batonly_connector::daemon::DaemonHandle, clock: &ManualClock) {
    clock.advance(120);
    runs(h, 2).await;
}

/// Open tasks on B's connector.
fn open_count(h: &batonly_connector::daemon::DaemonHandle) -> usize {
    h.orchestrator().store().open_tasks().unwrap().len()
}

/// An expired grant frees the shared agent once the runtime has cleaned
/// it: the next requester is granted it, and sees none of the previous
/// requester's conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_grant_frees_the_agent_and_the_next_requester_starts_clean() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("exp-b"), scratch("exp-a"), scratch("exp-c"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_cleanable(true);
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;
    let mut a = A::open(&a_dir).await;
    a.until("A's grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "A's private notes");
    a.until("A's task", |r| state_is(r, &local, TaskState::Completed))
        .await;

    // Not yet expired: C is refused.
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(fake.clean_calls().is_empty());

    expire(&h, &clock).await;
    assert_eq!(fake.clean_calls(), ["research"], "cleaned once");
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::Freed)]
    );
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], true, "{v}");

    let mut req_c = A::open(&c_dir).await;
    req_c
        .until("C's grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut req_c, &b, "C asks");
    req_c
        .until("C's task", |r| state_is(r, &local, TaskState::Completed))
        .await;
    let subs = fake.submissions();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[1].peer, c_id);
    assert!(
        fake.memory_seen_by(&subs[1].task_id).is_empty(),
        "C found {:?} of A's work in the agent",
        fake.memory_seen_by(&subs[1].task_id)
    );
    daemon.shutdown().await;
}

/// A task still running when the grant expires is never cut off: nothing
/// is cleaned and the agent stays held while it runs, and it is freed when
/// the task ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_task_is_not_cut_off_by_expiry_and_the_agent_frees_when_it_ends() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("run-b"), scratch("run-a"), scratch("run-c"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_cleanable(true);
    fake.script(Behaviour::Block);
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;
    let mut a = A::open(&a_dir).await;
    a.until("A's grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let local = send(&mut a, &b, "a long job");
    a.until("the task is sent", |r| {
        r.store()
            .task(&local)
            .unwrap()
            .is_some_and(|t| t.task_id.is_some())
    })
    .await;
    poll_until("the task is running", Duration::from_millis(10), || {
        fake.submissions().len() == 1 && open_count(&h) == 1
    })
    .await;

    expire(&h, &clock).await;
    assert_eq!(open_count(&h), 1, "the task is still running");
    assert!(fake.cancel_calls().is_empty(), "nothing was cancelled");
    assert!(fake.clean_calls().is_empty(), "nothing cleaned mid-task");
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::Finishing)]
    );
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "still held while the task runs: {v}");

    // It ends: the agent is cleaned and freed.
    fake.release_blocked(&Behaviour::complete_text("done"));
    poll_until("the task ends", Duration::from_millis(10), || {
        open_count(&h) == 0
    })
    .await;
    runs(&h, 2).await;
    assert_eq!(fake.clean_calls(), ["research"]);
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], true, "{v}");
    daemon.shutdown().await;
}

/// An agent the runtime cannot clean stays reserved until B revokes, with
/// its own state; a failed clean decides nothing and is tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncleanable_agent_stays_reserved_with_its_own_state_until_revoked() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("unc-b"), scratch("unc-a"), scratch("unc-c"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;

    // A clean that fails decides nothing: the agent stays held, and the
    // next tick asks again.
    fake.set_clean_fails(true);
    expire(&h, &clock).await;
    // `expire` waits for two passes, and the first may have started before
    // the clock moved: wait for the second ask rather than assume it.
    poll_until(
        "the clean is asked again",
        Duration::from_millis(10),
        || fake.clean_calls().len() >= 2,
    )
    .await;
    assert!(expiry_of(&b_dir, &h, &a_id, &clock).is_empty());
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");

    // The runtime cannot clean it: reserved, once, until B revokes.
    fake.set_clean_fails(false);
    let before = fake.clean_calls().len();
    runs(&h, 2).await;
    assert_eq!(fake.clean_calls().len(), before + 1, "decided once");
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::ReservedUncleanable)]
    );
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    runs(&h, 2).await;
    assert_eq!(fake.clean_calls().len(), before + 1, "not asked again");
    assert_ne!(
        ExpiryState::ReservedUncleanable.code(),
        ExpiryState::Freed.code()
    );

    h.revoke_grant(&a_id, "done").await.unwrap();
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], true, "{v}");
    daemon.shutdown().await;
}

/// Renewing an expired grant makes the stored outcome stale: the agent is
/// held again (unless someone else took it meanwhile).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renewing_an_expired_grant_takes_the_agent_back() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("ren-b"), scratch("ren-a"), scratch("ren-c"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_cleanable(true);
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;
    expire(&h, &clock).await;
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::Freed)]
    );
    // Nobody took it: A renews (a new expiry), and holds it again.
    let spec = GrantSpec {
        expires_at: Some(clock.now().plus_seconds(3600)),
        ..auto_spec()
    };
    h.issue_tied(&a_id, &spec).await.unwrap();
    assert!(expiry_of(&b_dir, &h, &a_id, &clock).is_empty());
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    daemon.shutdown().await;
}

/// R1: the release is serialised with grant operations. A clean that is
/// slow holds `grant_ops`, so a renewal waits for it; the clean never runs
/// over a task of the renewed grant, and the renewed grant holds the agent
/// again and its task is not cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_clean_is_not_run_over_a_renewal_and_its_new_task() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, c_dir) = (scratch("slow-b"), scratch("slow-a"), scratch("slow-c"));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    fake.set_cleanable(true);
    let reached = fake.gate_clean();
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;
    let mut a = A::open(&a_dir).await;
    a.until("A's grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    let first_revision = h.grant_for(&a_id).unwrap().unwrap().revision;

    // The grant expires and the clean begins, then waits (a slow runtime).
    clock.advance(120);
    reached.notified().await;

    // B renews while it runs. The renewal waits for the clean: the release
    // holds grant operations, and ticks go on meanwhile.
    let renew = {
        let (h2, a2) = (daemon.handle(), a_id.clone());
        let spec = GrantSpec {
            expires_at: Some(clock.now().plus_seconds(3600)),
            ..auto_spec()
        };
        tokio::spawn(async move { h2.issue_tied(&a2, &spec).await })
    };
    passes(&h, 5).await;
    assert_eq!(
        h.grant_for(&a_id).unwrap().unwrap().revision,
        first_revision,
        "the renewal did not land while the clean ran"
    );

    // The clean finishes, then the renewal lands, then A's task runs.
    fake.release_clean();
    renew.await.unwrap().unwrap();
    a.until("the renewed grant", |r| {
        r.grant(&b)
            .unwrap()
            .is_some_and(|g| g.revision > first_revision)
    })
    .await;
    let local = send(&mut a, &b, "after the renewal");
    a.until("A's task", |r| state_is(r, &local, TaskState::Completed))
        .await;
    assert_eq!(
        fake.held_at_clean(),
        [0],
        "the clean ran over no task of the agent"
    );
    // Renewed: A holds the agent again.
    let v = issue_for(&b_dir, &c_id).await;
    assert_eq!(v["ok"], false, "{v}");
    daemon.shutdown().await;
}

/// R3: an "uncleanable" outcome is asked again once per connector start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncleanable_outcome_is_asked_again_at_the_next_start() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("again-b"), scratch("again-a"));
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let clock = ManualClock::new(Timestamp::now());
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    issue_short(&h, &a_id, clock.now()).await;
    expire(&h, &clock).await;
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::ReservedUncleanable)]
    );
    daemon.shutdown().await;

    // A runtime that can clean now: the next start decides again.
    fake.set_cleanable(true);
    let daemon = start_b_clocked(&b_dir, &fake, &clock).await;
    let h = daemon.handle();
    runs(&h, 2).await;
    assert_eq!(
        expiry_of(&b_dir, &h, &a_id, &clock),
        [("research".to_owned(), ExpiryState::Freed)]
    );
    daemon.shutdown().await;
}

// ---------- commit and job: revoke, stop, pause (#289 PR 4b) ----------

/// One peer of a commit-and-job test.
struct CxPeer {
    id: DeviceId,
    key: batonly_core::crypto::DeviceKey,
    enc: [u8; 32],
    grant: String,
    task: Option<String>,
}

/// B with `test.hold` commands and faults, `peers` paired requesters with a
/// grant each (and, with `tasks`, a task running in the runtime), and a
/// cancel gate that holds every runtime stop until the test opens it.
struct Cx {
    _relay: Relay,
    b: DeviceId,
    daemon: Daemon,
    fake: FakeAdapter,
    faults: Lanes,
    gate: Arc<tokio::sync::Semaphore>,
    peers: Vec<CxPeer>,
    b_dir: common::Scratch,
}

async fn start_b_commit(
    b_dir: &Path,
    fake: &FakeAdapter,
    faults: &Lanes,
    multiple: bool,
) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    o.faults = Some(Arc::clone(faults));
    o.sharing.multiple_requesters = multiple;
    let d = Daemon::start(o).unwrap();
    assert!(d.wait_ready(T).await, "daemon reconciled");
    d
}

async fn commit_env(name: &str, peers: usize, tasks: bool) -> Cx {
    use batonly_connector::daemon::supervise::Faults;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch(&format!("{name}-b"));
    let mut dirs = Vec::new();
    let mut b = None;
    let mut ids = Vec::new();
    for i in 0..peers {
        let a_dir = scratch(&format!("{name}-a{i}"));
        let (b_id, a_id) = pair(&relay, &b_dir, &a_dir).await;
        b = Some(b_id);
        dirs.push(a_dir);
        ids.push(a_id);
    }
    let b = b.unwrap();
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // Every task blocks (a script serves one task only).
    fake.set_default(Behaviour::Block);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fake.set_cancel_gate(Some(Arc::clone(&gate)));
    let faults = Faults::new();
    let daemon = start_b_commit(&b_dir, &fake, &faults, peers > 1).await;
    let h = daemon.handle();
    let mut out = Vec::new();
    for (i, (a_dir, id)) in dirs.iter().zip(&ids).enumerate() {
        let v = issue_for(&b_dir, id).await;
        assert_eq!(v["ok"], true, "{v}");
        let (key, enc) = a_keys(a_dir, &b);
        let grant = h.grant_for(id).unwrap().unwrap().grant_id.to_string();
        let mut task = None;
        if tasks {
            deliver(
                &h,
                &queued_send(&key, &b, &enc, 10_001, &grant, &format!("first-{i}"), None),
            );
            until_b("the task runs in the runtime", || {
                fake.submissions().iter().filter(|s| &s.peer == id).count() == 1
            })
            .await;
            task = Some(open_task_of(&h, id).await);
        }
        out.push(CxPeer {
            id: id.clone(),
            key,
            enc,
            grant,
            task,
        });
    }
    drop(h);
    Cx {
        _relay: relay,
        b_dir,
        b,
        daemon,
        fake,
        faults,
        gate,
        peers: out,
    }
}

/// The id of `peer`'s open task, once it is stored.
async fn open_task_of(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> String {
    let mut found = None;
    until_b("the peer's open task", || {
        found = h
            .orchestrator()
            .store()
            .open_tasks()
            .unwrap()
            .into_iter()
            .find(|t| &t.requester == peer)
            .map(|t| t.task_id);
        found.is_some()
    })
    .await;
    found.unwrap()
}

fn revoke_body(peer: &DeviceId) -> Value {
    json!({"op": "grant.revoke", "peer": peer, "reason": "incident"})
}

fn kinds_to(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> Vec<String> {
    h.wire().sent_kinds(peer).unwrap()
}

fn count_kind(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId, kind: &str) -> usize {
    kinds_to(h, peer).iter().filter(|k| *k == kind).count()
}

/// Wait until `peer` has been sent `n` messages of `kind`. A message queued
/// by a job is sealed by whichever task holds the outbox flush at the time
/// (`Orchestrator::flush` returns when another holds it), so it can appear a
/// moment after the job's end: assert it only after this wait.
async fn until_kind_count(
    h: &batonly_connector::daemon::DaemonHandle,
    peer: &DeviceId,
    kind: &str,
    n: usize,
) {
    until_b(&format!("{n} {kind} sent"), || {
        count_kind(h, peer, kind) == n
    })
    .await;
}

/// A stopped runtime call is released: every stop of the test goes through.
fn open_stops(gate: &Arc<tokio::sync::Semaphore>) {
    gate.add_permits(1000);
}

/// The headline: both slow workers hold a command, yet a revoke commits at
/// once (the grant is revoked, the task is `CANCELED`), and its result is
/// written only when its job ends, after the held stop is released. The
/// CLI sees it running meanwhile; A is told `grant.revoke` last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_commits_at_once_and_answers_when_its_job_ends() {
    let cx = commit_env("c4b-revoke", 1, true).await;
    let h = cx.daemon.handle();
    let (a, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    queue_command(&h, &hold("w1", "peer-x"));
    queue_command(&h, &hold("w2", "peer-y"));
    until_b("both slow workers hold a command", || {
        cx.faults.command_log().len() == 2
    })
    .await;
    let n = queue_command(&h, &revoke_body(&a));

    // The commit is durable and in force before anything is stopped.
    until_b("the grant revoked", || revoked(&h, &a)).await;
    until_b("the task canceled", || {
        canceled_reasons(&h) == ["grant_revoked"]
    })
    .await;
    // The commit is short: the job starts long before a stop could time out
    // (the stop is held, and `cancel_timeout` is 45 s), so a commit that
    // awaited the stops would miss this bound.
    let started = tokio::time::timeout(Duration::from_secs(15), async {
        while h.orchestrator().revocation_jobs() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        started.is_ok(),
        "the revocation job did not start within 15 s"
    );
    assert!(
        !h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty(),
        "the revocation is pending until its job ends"
    );
    until_b("the CLI sees it running", || {
        running_marks(&h).0.contains(&n.to_string())
    })
    .await;
    // The job is held in the runtime stop; the result is not written, A has
    // not been told, and both slow workers are still held.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(h.wire().command_result(n).unwrap().is_none());
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 0);
    assert_eq!(
        cx.faults.command_log().len(),
        2,
        "{:?}",
        cx.faults.command_log()
    );

    open_stops(&cx.gate);
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["canceled"], json!([task]), "{v}");
    until_b("the job ended", || h.orchestrator().revocation_jobs() == 0).await;
    assert!(
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
    );
    until_kind_count(&h, &a, "grant.revoke", 1).await;
    until_b("the mark cleared", || {
        !running_marks(&h).0.contains(&n.to_string())
    })
    .await;
    cx.faults.open_command_gate("w1");
    cx.faults.open_command_gate("w2");
    cx.daemon.shutdown().await;
}

/// A second revoke of a grant whose job still runs is answered at once with
/// "already running"; the first one's result still comes when its job ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_revoke_of_the_same_grant_is_refused_at_once() {
    let cx = commit_env("c4b-second", 1, true).await;
    let h = cx.daemon.handle();
    let a = cx.peers[0].id.clone();
    let first = queue_command(&h, &revoke_body(&a));
    until_b("the job running", || {
        h.orchestrator().revocation_jobs() == 1
    })
    .await;
    let second = queue_command(&h, &revoke_body(&a));
    let v = result_of(&h, second).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("already running"),
        "{v}"
    );
    assert!(h.wire().command_result(first).unwrap().is_none());
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, first).await["ok"], true);
    until_kind_count(&h, &a, "grant.revoke", 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 1, "revoked once");
    cx.daemon.shutdown().await;
}

/// A revoke of one peer commits while another peer's revocation job is held
/// in its runtime stop (the old single worker serialised them).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_commits_while_another_peers_revoke_job_is_held() {
    let cx = commit_env("c4b-two", 2, true).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    let nx = queue_command(&h, &revoke_body(&x));
    until_b("X's job running", || {
        h.orchestrator().revocation_jobs() == 1
    })
    .await;
    let ny = queue_command(&h, &revoke_body(&y));
    // Y's commit is durable before its job is counted: wait on the count too.
    until_b(
        "Y revoked and its task canceled while X's job is held, both jobs running",
        || {
            revoked(&h, &y)
                && canceled_reasons(&h).len() == 2
                && h.orchestrator().revocation_jobs() == 2
        },
    )
    .await;
    assert!(h.wire().command_result(nx).unwrap().is_none());
    assert!(h.wire().command_result(ny).unwrap().is_none());
    open_stops(&cx.gate);
    for n in [nx, ny] {
        assert_eq!(result_of(&h, n).await["ok"], true);
    }
    cx.daemon.shutdown().await;
}

/// `task.stop`: the task is `CANCELED` at once and the proxy cut first; the
/// stop job answers with the truthful flags when the runtime stop ends.
/// `sharing.pause` the same: paused and canceled at once, answered by its
/// job.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_and_pause_commit_at_once_and_answer_with_the_flags_when_the_stop_ends() {
    let cx = commit_env("c4b-stop", 1, true).await;
    let h = cx.daemon.handle();
    let (peer, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    queue_command(&h, &hold("w1", "peer-x"));
    queue_command(&h, &hold("w2", "peer-y"));
    until_b("both slow workers hold a command", || {
        cx.faults.command_log().len() == 2
    })
    .await;

    let n = queue_command(&h, &json!({"op": "task.stop", "task": task}));
    until_b("canceled by the provider", || {
        canceled_reasons(&h) == ["canceled_by_provider"]
    })
    .await;
    until_b("the stop job running", || h.orchestrator().stop_jobs() == 1).await;
    until_b("the CLI sees it running", || {
        running_marks(&h).0.contains(&n.to_string())
    })
    .await;
    // The stop job's claim is held to its end: no tick starts a second job.
    assert!(
        h.orchestrator().is_stopping(&task),
        "the stop claim is held"
    );
    // The urgent worker is free while the stop is held: an urgent command
    // queued now is answered before the gate opens (a stop that waited for
    // its job on the urgent worker would leave it unanswered).
    let urgent = queue_command(&h, &json!({"op": "starter.status"}));
    let _ = result_of(&h, urgent).await;
    assert!(h.wire().command_result(n).unwrap().is_none());
    assert!(h.orchestrator().is_stopping(&task), "still held");
    // A second stop while the first still runs is refused, not answered as
    // done: its flags are not known yet (the `cancel_pending` guard).
    let second_stop = queue_command(&h, &json!({"op": "task.stop", "task": task}));
    let refused = result_of(&h, second_stop).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("already ended"),
        "{refused}"
    );
    assert!(refused.get("task").is_none(), "{refused}");
    assert!(h.wire().command_result(n).unwrap().is_none());
    open_stops(&cx.gate);
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["task"]["task_id"], json!(task), "{v}");
    assert_eq!(v["task"]["runtime_stopped"], true, "{v}");
    assert!(v["task"].get("already_stopped").is_none(), "{v}");
    until_b("the stop job ended", || h.orchestrator().stop_jobs() == 0).await;
    until_b("the claim released", || {
        !h.orchestrator().is_stopping(&task)
    })
    .await;
    assert_eq!(
        cx.fake.peak_cancels_in_flight(),
        1,
        "one stop reached the runtime"
    );

    // The same stop again (a row run again after a crash answers the same
    // way): ok, the stored flags, marked as already done.
    let again = queue_command(&h, &json!({"op": "task.stop", "task": task}));
    let w = result_of(&h, again).await;
    assert_eq!(w["ok"], true, "{w}");
    assert_eq!(w["task"]["already_stopped"], true, "{w}");
    assert_eq!(
        w["task"]["runtime_stopped"], v["task"]["runtime_stopped"],
        "{w}"
    );
    assert_eq!(
        w["task"]["runtime_may_continue"], v["task"]["runtime_may_continue"],
        "{w}"
    );

    // Pause: a second task, the stop held again.
    let gate2 = Arc::new(tokio::sync::Semaphore::new(0));
    cx.fake.set_cancel_gate(Some(Arc::clone(&gate2)));
    let pr = &cx.peers[0];
    deliver(
        &h,
        &queued_send(&pr.key, &cx.b, &pr.enc, 10_002, &pr.grant, "second", None),
    );
    until_b("the second task runs", || cx.fake.submissions().len() == 2).await;
    let second = open_task_of(&h, &peer).await;
    let n = queue_command(&h, &json!({"op": "sharing.pause"}));
    until_b("paused and the task canceled", || {
        h.orchestrator().sharing_paused().is_some()
            && canceled_reasons(&h).contains(&"sharing_paused".to_owned())
    })
    .await;
    until_b("the pause job running", || {
        h.orchestrator().stop_jobs() == 1
    })
    .await;
    // The pause job holds the stop claim of its task; the urgent worker is
    // free: an urgent command is answered before the gate opens.
    assert!(
        h.orchestrator().is_stopping(&second),
        "the pause holds the claim"
    );
    let urgent = queue_command(&h, &json!({"op": "starter.status"}));
    let _ = result_of(&h, urgent).await;
    assert!(h.wire().command_result(n).unwrap().is_none());
    assert!(h.orchestrator().is_stopping(&second), "still held");
    gate2.add_permits(1000);
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["canceled"], json!([second]), "{v}");
    assert_eq!(v["already_paused"], false, "{v}");
    until_b("the claim released", || {
        !h.orchestrator().is_stopping(&second)
    })
    .await;
    // A task the pause ended is not B's own stop: refused, not reported as
    // a stop B did (the `canceled_by_provider` guard).
    let stop_paused = queue_command(&h, &json!({"op": "task.stop", "task": second}));
    let refused_paused = result_of(&h, stop_paused).await;
    assert_eq!(refused_paused["ok"], false, "{refused_paused}");
    assert!(
        refused_paused["error"]
            .as_str()
            .unwrap()
            .contains("already ended"),
        "{refused_paused}"
    );
    assert!(refused_paused.get("task").is_none(), "{refused_paused}");
    cx.faults.open_command_gate("w1");
    cx.faults.open_command_gate("w2");
    cx.daemon.shutdown().await;
}

/// A `grant.issue` command for `peer`, tied to its live grant as the CLI
/// ties it.
fn issue_body(b_dir: &Path, peer: &DeviceId) -> Value {
    let live = batonly_connector::daemon::list_grants(b_dir)
        .unwrap()
        .into_iter()
        .find_map(|(p, g)| (&p == peer).then_some(g));
    json!({"op": "grant.issue", "peer": peer, "spec": common::tied(live, auto_spec()), "confirmed": true})
}

/// X and Y each have a slow command held; X has an issue and an unpairing
/// queued behind it, Y an issue. B revokes X: the revoke commits at once and
/// X's earlier issue is finished `superseded`, durably, and never runs.
/// X's unpairing (a safety command) and Y's issue are not touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_supersedes_the_earlier_queued_issue_of_its_peer_and_nothing_else() {
    let cx = commit_env("c4b-supersede", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    let provisioned = cx.fake.provisioned_peers().len();
    queue_command(&h, &hold("wx", &x.to_string()));
    queue_command(&h, &hold("wy", &y.to_string()));
    until_b("both holds run", || cx.faults.command_log().len() == 2).await;
    let issue_x = queue_command(&h, &issue_body(&cx.b_dir, &x));
    let unpair_x = queue_command(
        &h,
        &json!({"op": "peer.remove", "peer": x, "pin": "not the pin shown"}),
    );
    let issue_y = queue_command(&h, &issue_body(&cx.b_dir, &y));
    // They wait behind their peers' holds.
    tokio::time::sleep(Duration::from_millis(600)).await;
    for n in [issue_x, unpair_x, issue_y] {
        assert!(h.wire().command_result(n).unwrap().is_none(), "{n} waits");
    }

    let revoke = queue_command(&h, &revoke_body(&x));
    let v = result_of(&h, issue_x).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "superseded", "{v}");
    assert!(h.wire().command_result(unpair_x).unwrap().is_none());
    assert!(h.wire().command_result(issue_y).unwrap().is_none());
    // Superseded while X's hold is still running: durable, not by luck.
    // Two slow workers start the two holds in either order.
    let mut log = cx.faults.command_log();
    log.sort();
    assert_eq!(log, ["start:wx", "start:wy"]);
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);

    // X's hold ends: the unpairing runs (and is refused for its pin; it was
    // not superseded), the issue never does.
    cx.faults.open_command_gate("wx");
    let v = result_of(&h, unpair_x).await;
    assert_ne!(v["code"], "superseded", "{v}");
    cx.faults.open_command_gate("wy");
    let v = result_of(&h, issue_y).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        result_of(&h, issue_x).await["code"],
        "superseded",
        "still the same"
    );
    assert!(revoked(&h, &x), "no active grant for X");
    assert_eq!(
        cx.fake.provisioned_peers().len(),
        provisioned + 1,
        "only Y's issue provisioned anything"
    );
    until_kind_count(&h, &x, "grant.revoke", 1).await;
    until_kind_count(&h, &x, "grant.issue", 1).await;
    let kinds = kinds_to(&h, &x);
    let at = |k: &str| kinds.iter().position(|e| e == k);
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1, "{kinds:?}");
    assert!(at("grant.issue") < at("grant.revoke"), "{kinds:?}");
    cx.daemon.shutdown().await;
}

/// The superseded row is finished durably: after a crash the issue does not
/// come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_superseded_issue_does_not_come_back_after_a_crash() {
    let mut cx = commit_env("c4b-superseded-crash", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let provisioned = cx.fake.provisioned_peers().len();
    queue_command(&h, &hold("wx", &x.to_string()));
    until_b("the hold runs", || cx.faults.command_log().len() == 1).await;
    let issue = queue_command(&h, &issue_body(&cx.b_dir, &x));
    let revoke = queue_command(&h, &revoke_body(&x));
    assert_eq!(result_of(&h, issue).await["code"], "superseded");
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    drop(h);
    cx.daemon.kill().await;

    cx.faults.open_command_gate("wx");
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(result_of(&h, issue).await["code"], "superseded");
    assert!(revoked(&h, &x));
    assert_eq!(cx.fake.provisioned_peers().len(), provisioned);
    until_kind_count(&h, &x, "grant.issue", 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1);
    cx.daemon.shutdown().await;
}

/// Crash before the commit: the revoke row is queued, nothing is changed,
/// and the next start runs it whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_before_the_commit_leaves_the_revoke_to_run_at_the_next_start() {
    let mut cx = commit_env("c4b-crash-before", 1, true).await;
    let h = cx.daemon.handle();
    let (a, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    drop(h);
    cx.daemon.kill().await;
    // Queued while no daemon runs.
    let out = batonly_connector::daemon::submit_command(
        &cx.b_dir,
        &revoke_body(&a),
        Duration::from_millis(300),
    )
    .await
    .unwrap();
    assert!(matches!(out, CommandOutcome::Queued(_)), "{out:?}");

    open_stops(&cx.gate);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    until_b("revoked at the next start", || revoked(&h, &a)).await;
    until_b("the task canceled and A told", || {
        count_kind(&h, &a, "grant.revoke") == 1
            && h.orchestrator()
                .store()
                .task(&task)
                .unwrap()
                .is_some_and(|t| t.state == batonly_core::a2a::TaskState::Canceled)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 1, "revoked once");
    cx.daemon.shutdown().await;
}

/// Crash after the commit, before the job: the revocation is pending and
/// the task `CANCELED` with its cancel pending; the next start finishes
/// both, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_between_the_commit_and_the_job_is_finished_at_the_next_start() {
    let mut cx = commit_env("c4b-crash-commit", 1, true).await;
    let h = cx.daemon.handle();
    let (a, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    cx.faults.hold_point("revoke_committed");
    queue_command(&h, &revoke_body(&a));
    until_b("the commit made, the job not started", || {
        cx.faults
            .command_log()
            .contains(&"start:revoke_committed".to_owned())
    })
    .await;
    assert!(revoked(&h, &a));
    assert_eq!(h.orchestrator().revocation_jobs(), 0, "no job yet");
    assert_eq!(
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .len(),
        1
    );
    assert!(
        h.orchestrator()
            .store()
            .task(&task)
            .unwrap()
            .is_some_and(|t| t.cancel_pending),
        "the task is canceled with its cancel pending"
    );
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 0);
    drop(h);
    cx.daemon.kill().await;

    cx.faults.release_point("revoke_committed");
    open_stops(&cx.gate);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    until_b("the revocation finished", || {
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
            && count_kind(&h, &a, "grant.revoke") == 1
    })
    .await;
    until_b("the task's cancel finished", || {
        h.orchestrator()
            .store()
            .task(&task)
            .unwrap()
            .is_some_and(|t| !t.cancel_pending)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 1, "told once");
    cx.daemon.shutdown().await;
}

/// Crash in the middle of the job (held in the runtime stop): the next
/// start finishes it, A is told once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_in_the_middle_of_the_job_is_finished_at_the_next_start() {
    let mut cx = commit_env("c4b-crash-job", 1, true).await;
    let h = cx.daemon.handle();
    let (a, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    queue_command(&h, &revoke_body(&a));
    until_b("the job held in the stop", || {
        h.orchestrator().revocation_jobs() == 1 && canceled_reasons(&h).len() == 1
    })
    .await;
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 0);
    drop(h);
    cx.daemon.kill().await;

    open_stops(&cx.gate);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    until_b("the revocation finished", || {
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
            && count_kind(&h, &a, "grant.revoke") == 1
    })
    .await;
    assert!(
        h.orchestrator()
            .store()
            .task(&task)
            .unwrap()
            .is_some_and(|t| !t.cancel_pending)
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 1, "told once");
    cx.daemon.shutdown().await;
}

/// Crash after the job, before the command's result: the row is unfinished
/// and polled again; the revoke is not run a second time, and the answer
/// says it was already revoked (not "no grant").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_job_and_before_the_result_answers_already_revoked() {
    let mut cx = commit_env("c4b-crash-result", 1, true).await;
    let h = cx.daemon.handle();
    let (a, task) = (cx.peers[0].id.clone(), cx.peers[0].task.clone().unwrap());
    open_stops(&cx.gate);
    cx.faults.hold_point("revoke_result");
    let n = queue_command(&h, &revoke_body(&a));
    until_b("the job ended, the result held back", || {
        cx.faults
            .command_log()
            .contains(&"start:revoke_result".to_owned())
    })
    .await;
    assert!(
        h.orchestrator()
            .store()
            .pending_revocations()
            .unwrap()
            .is_empty()
    );
    until_kind_count(&h, &a, "grant.revoke", 1).await;
    assert!(h.wire().command_result(n).unwrap().is_none());
    drop(h);
    cx.daemon.kill().await;

    cx.faults.release_point("revoke_result");
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["already_revoked"], true, "{v}");
    assert_eq!(v["canceled"], json!([task]), "what the job did: {v}");
    assert_eq!(count_kind(&h, &a, "grant.revoke"), 1, "not revoked twice");
    until_b("the record cleared", || {
        h.wire()
            .meta(&format!("daemon/revoke_done/{n}"))
            .unwrap()
            .is_none()
    })
    .await;
    cx.daemon.shutdown().await;
}

/// A slow command that names a peer is stamped with the peer's epoch when it
/// is queued, by its number; a revoke of the peer moves the epoch, and a
/// command queued after it is stamped with the new one. The stamp goes when
/// the command ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_epoch_is_stamped_at_queue_time_and_grows_at_a_revoke() {
    let cx = commit_env("c4b-epoch", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    queue_command(&h, &hold("wx", &x.to_string()));
    until_b("the hold runs", || cx.faults.command_log().len() == 1).await;
    assert_eq!((h.peer_epoch(&x), h.peer_epoch(&y)), (0, 0));
    let first = queue_command(&h, &issue_body(&cx.b_dir, &x));
    until_b("the stamp", || h.command_baseline(first).is_some()).await;
    assert_eq!(h.command_baseline(first), Some((x.clone(), 0)));

    let revoke = queue_command(&h, &revoke_body(&x));
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    assert_eq!(h.peer_epoch(&x), 1, "bumped by the revoke");
    assert_eq!(h.peer_epoch(&y), 0, "another peer's epoch is not touched");
    assert_eq!(result_of(&h, first).await["code"], "superseded");
    // It ends when its worker reaches it, after X's hold.
    cx.faults.open_command_gate("wx");
    until_b("the stamp goes with the command", || {
        h.command_baseline(first).is_none()
    })
    .await;
    // A command queued after the revoke is stamped with the new epoch.
    // Held behind a second hold of X, so it is still queued when read.
    queue_command(&h, &hold("wx2", &x.to_string()));
    until_b("the second hold runs", || {
        cx.faults.command_log().contains(&"start:wx2".to_owned())
    })
    .await;
    let later = queue_command(&h, &issue_body(&cx.b_dir, &x));
    until_b("the new stamp", || h.command_baseline(later).is_some()).await;
    assert_eq!(h.command_baseline(later), Some((x.clone(), 1)));
    cx.faults.open_command_gate("wx2");
    let _ = result_of(&h, later).await;
    cx.daemon.shutdown().await;
}

/// The copies' sweep is a follow-up after the result: with the sweep held,
/// the revoke's result is still written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_result_is_written_before_the_copies_sweep() {
    let cx = commit_env("c4b-sweep", 1, true).await;
    let h = cx.daemon.handle();
    let a = cx.peers[0].id.clone();
    open_stops(&cx.gate);
    cx.faults.hold_point("sweep_copies");
    let n = queue_command(&h, &revoke_body(&a));
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    cx.faults.release_point("sweep_copies");
    cx.daemon.shutdown().await;
}

// ---------- 5a: an issue against a revoke (#289) ----------

/// The `grant/<peer>` pointer B keeps to the peer's current grant.
fn grant_pointer(h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) -> Option<String> {
    h.wire().meta(&format!("grant/{peer}")).unwrap()
}

/// An issue held at the runtime's provisioning of the peer, with the gate
/// to release it.
struct HeldIssue {
    reached: Arc<tokio::sync::Notify>,
    go: Arc<tokio::sync::Semaphore>,
}

fn hold_provisioning(fake: &FakeAdapter) -> HeldIssue {
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Semaphore::new(0));
    fake.set_provision_gate(Some((Arc::clone(&reached), Arc::clone(&go))));
    HeldIssue { reached, go }
}

async fn reached(held: &HeldIssue) {
    tokio::time::timeout(T, held.reached.notified())
        .await
        .expect("the issue reached provisioning");
}

/// An issue that began before a revoke committed and finishes after it
/// stores no grant, leaves no pointer change, sends no `grant.issue`, and
/// gives the runtime identity back. The revoke's answer is the one it gives
/// with no issue running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_started_before_a_revoke_stores_nothing() {
    let cx = commit_env("5a-lose", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let pointer = grant_pointer(&h, &x);
    let held = hold_provisioning(&cx.fake);
    let spec = common::tied(Some(before.clone()), auto_spec());
    let issue = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    reached(&held).await;
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    let v = result_of(&h, revoke).await;
    assert_eq!(v["ok"], true, "the revoke is answered as usual: {v}");
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    let revoked_grant = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(revoked_grant.status, GrantStatus::Revoked);
    let drops = cx.fake.dropped_peers().len();

    held.go.add_permits(10);
    let err = issue
        .await
        .unwrap()
        .expect_err("the overtaken issue is refused");
    assert_eq!(err.code(), Some("superseded"), "{err}");

    let after = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(after, revoked_grant, "the stored grant is the revoked one");
    assert_eq!(after.grant_id, before.grant_id);
    assert_eq!(grant_pointer(&h, &x), pointer);
    assert_eq!(
        cx.fake.dropped_peers().len(),
        drops + 1,
        "the losing issue gave the runtime identity back"
    );
    until_kind_count(&h, &x, "grant.revoke", 1).await;
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1, "no grant.issue sent");
    cx.daemon.shutdown().await;
}

/// A second issue for the same peer, called before the revoke and waiting
/// behind the first (`grant_ops`), began before the revoke: it is refused
/// too, with no grant stored, and its undo does not disturb the first's.
/// An issue called after the revoke is granted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_waiting_for_grant_ops_when_a_revoke_commits_is_refused() {
    let cx = commit_env("5a-second", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let held = hold_provisioning(&cx.fake);
    let first = {
        let (h, x) = (h.clone(), x.clone());
        let spec = common::tied(Some(before.clone()), auto_spec());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    reached(&held).await;
    // The second issue must have begun before the revoke is queued (#1334):
    // a task that first runs after the revoke began after it, and is rightly
    // granted. Its first poll takes the stamp (`issue_grant_noting` takes it
    // before any wait); the revoke is queued only after that poll. What
    // this guarantees is only that the stamp is taken before the revoke is
    // queued: the poll ends Pending at its first wait (the model check or
    // `grant_ops`, which the first holds), and Ready would fail the assert.
    let (began_tx, began) = tokio::sync::oneshot::channel();
    let second = {
        let (h, x) = (h.clone(), x.clone());
        let spec = common::tied(None, auto_spec());
        tokio::spawn(async move {
            let mut issue = std::pin::pin!(h.issue_grant(&x, &spec));
            let first_poll =
                std::future::poll_fn(|c| std::task::Poll::Ready(issue.as_mut().poll(c))).await;
            match first_poll {
                std::task::Poll::Ready(r) => {
                    let _ = began_tx.send(false);
                    r
                }
                std::task::Poll::Pending => {
                    let _ = began_tx.send(true);
                    issue.await
                }
            }
        })
    };
    assert!(
        tokio::time::timeout(T, began)
            .await
            .expect("the second issue began")
            .unwrap(),
        "the second issue took its stamp before the revoke is queued (its first poll ended Pending, not Ready)"
    );
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    held.go.add_permits(10);
    let err = first.await.unwrap().expect_err("the first loses");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    let err = second.await.unwrap().expect_err("the second began before");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    let now = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(now.status, GrantStatus::Revoked);
    assert_eq!(now.grant_id, before.grant_id);
    assert_eq!(grant_pointer(&h, &x), Some(before.grant_id.to_string()));
    cx.fake.set_provision_gate(None);
    let third = h
        .issue_grant(&x, &common::tied(None, auto_spec()))
        .await
        .expect("an issue called after the revoke is granted");
    assert_eq!(h.grant_for(&x).unwrap().unwrap().grant_id, third.grant_id);
    assert_eq!(grant_pointer(&h, &x), Some(third.grant_id.to_string()));
    until_kind_count(&h, &x, "grant.issue", 2).await;
    cx.daemon.shutdown().await;
}

/// An issue after the revoke is not poisoned by it: it began after, so it
/// is granted; and another peer's issue is not affected by this peer's
/// revoke.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_after_a_revoke_and_another_peers_issue_are_not_refused() {
    let cx = commit_env("5a-after", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    let issue_y = {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await })
    };
    reached(&held).await;
    // X's revoke commits while Y's issue is held.
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    held.go.add_permits(10);
    let g = issue_y.await.unwrap().expect("Y's issue is not superseded");
    assert_eq!(g.status, GrantStatus::Active);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    cx.fake.set_provision_gate(None);
    let again = h
        .issue_grant(&x, &common::tied(h.grant_for(&x).unwrap(), auto_spec()))
        .await
        .expect("an issue that begins after the revoke is granted");
    assert_eq!(again.status, GrantStatus::Active);
    assert_eq!(h.grant_for(&x).unwrap().unwrap().grant_id, again.grant_id);
    cx.daemon.shutdown().await;
}

/// A crash between the provisioning and the store leaves nothing owed: the
/// grant and its pointer are as they were, and no `grant.issue` was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_between_provisioning_and_the_store_leaves_nothing_owed() {
    let mut cx = commit_env("5a-crash", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let pointer = grant_pointer(&h, &x);
    let held = hold_provisioning(&cx.fake);
    let spec = common::tied(Some(before.clone()), auto_spec());
    let issue = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    reached(&held).await;
    let dropped = cx.fake.dropped_peers().len();
    drop(h);
    cx.daemon.kill().await;
    issue.abort();
    cx.fake.set_provision_gate(None);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, false).await;
    let h = cx.daemon.handle();
    assert_eq!(h.grant_for(&x).unwrap().unwrap(), before);
    assert_eq!(grant_pointer(&h, &x), pointer);
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1);
    // The grant is the old one and active, so the identity the runtime
    // holds for the peer is the old grant's: nothing was dropped, and
    // nothing is owed.
    assert_eq!(cx.fake.dropped_peers().len(), dropped);
    cx.daemon.shutdown().await;
}

/// An issue that begins while the peer's revoke has committed but its job
/// has not finished (a runtime stop is held) is refused, and stores
/// nothing; once the job ends, an issue is granted again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_during_an_unfinished_revoke_is_refused() {
    let cx = commit_env("5a-pending", 1, true).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let revoke = queue_command(&h, &revoke_body(&x));
    until_b("the revoke committed and its job is held", || {
        revoked(&h, &x) && h.orchestrator().revocation_jobs() == 1
    })
    .await;
    let revoked_grant = h.grant_for(&x).unwrap().unwrap();
    let provisioned = cx.fake.provisioned_peers().len();
    let err = h
        .issue_grant(&x, &common::tied(None, auto_spec()))
        .await
        .expect_err("refused while the revoke is unfinished");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    assert_eq!(h.grant_for(&x).unwrap().unwrap(), revoked_grant);
    assert_eq!(
        cx.fake.provisioned_peers().len(),
        provisioned,
        "a doomed issue provisions nothing"
    );
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the job ended", || h.orchestrator().revocation_jobs() == 0).await;
    let g = h
        .issue_grant(&x, &common::tied(None, auto_spec()))
        .await
        .expect("granted once the revoke has finished");
    assert_ne!(g.grant_id, before.grant_id);
    cx.daemon.shutdown().await;
}

/// A `grant.issue` command for `peer` that asks for a new grant (it was
/// built when the peer had none).
fn new_grant_body(b_dir: &Path, peer: &DeviceId) -> Value {
    let body = issue_body(b_dir, peer);
    assert_eq!(body["spec"]["expect_new"], true, "{body}");
    body
}

/// A started `grant.issue` command waiting for `grant_ops` when a revoke
/// commits and finishes stores no grant after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_started_command_waiting_for_grant_ops_loses_to_a_revoke() {
    let cx = commit_env("5a-cmd", 2, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    // A first new grant for X, then the one that waits.
    h.revoke_grant(&x, "setup").await.unwrap();
    until_b("setup revoke ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    // Both bodies are built before the first command is queued: once it has
    // run, X has a live grant and a body built then is tied to it, not new.
    let first_body = new_grant_body(&cx.b_dir, &x);
    let second_body = new_grant_body(&cx.b_dir, &x);
    let first = queue_command(&h, &first_body);
    assert_eq!(result_of(&h, first).await["ok"], true);
    let y = cx.peers[1].id.clone();
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await });
    }
    reached(&held).await;
    let second = queue_command(&h, &second_body);
    until_b("the command started and waits", || {
        running_marks(&h).0.contains(&second.to_string())
    })
    .await;
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    held.go.add_permits(20);
    let v = result_of(&h, second).await;
    assert_eq!(v["code"], "superseded", "{v}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Revoked
    );
    cx.daemon.shutdown().await;
}

/// The same for a command tied to the live grant and its revision: refused
/// `superseded`, not as a mismatch of the base.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::many_single_char_names)]
async fn a_started_tied_command_waiting_for_grant_ops_loses_to_a_revoke() {
    let cx = commit_env("5a-cmd-tied", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    let tied_body = issue_body(&cx.b_dir, &x);
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await });
    }
    reached(&held).await;
    let n = queue_command(&h, &tied_body);
    until_b("the command started and waits", || {
        running_marks(&h).0.contains(&n.to_string())
    })
    .await;
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    held.go.add_permits(20);
    let v = result_of(&h, n).await;
    assert_eq!(v["code"], "superseded", "{v}");
    cx.daemon.shutdown().await;
}

/// A started issue command the connector dies under is judged, when it is
/// run again, by the revoke that came after it was queued: the epoch is
/// memory only, the revoked grant is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_started_issue_is_refused_after_a_later_revoke() {
    let mut cx = commit_env("5a-replay", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    h.revoke_grant(&x, "setup").await.unwrap();
    until_b("setup revoke ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    // Both bodies are built before the first command is queued: once it has
    // run, X has a live grant and a body built then is tied to it, not new.
    let first_body = new_grant_body(&cx.b_dir, &x);
    let second_body = new_grant_body(&cx.b_dir, &x);
    let first = queue_command(&h, &first_body);
    assert_eq!(result_of(&h, first).await["ok"], true);
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await });
    }
    reached(&held).await;
    let second = queue_command(&h, &second_body);
    until_b("the command started and waits", || {
        running_marks(&h).0.contains(&second.to_string())
    })
    .await;
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    drop(h);
    cx.daemon.kill().await;
    cx.fake.set_provision_gate(None);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, true).await;
    let h = cx.daemon.handle();
    let v = result_of(&h, second).await;
    assert_eq!(v["code"], "superseded", "{v}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Revoked
    );
    cx.daemon.shutdown().await;
}

/// An unpair that has begun (its record is written before it waits for
/// `grant_ops`) overtakes an issue that is held: no grant is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpair_that_begins_during_an_issue_overtakes_it() {
    let cx = commit_env("5a-unpair", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let held = hold_provisioning(&cx.fake);
    let spec = common::tied(Some(before.clone()), auto_spec());
    let issue = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    reached(&held).await;
    let unpair = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.unpair(&x).await })
    };
    until_b("the unpairing is recorded", || {
        h.wire().meta(&format!("unpairing/{x}")).unwrap().is_some()
    })
    .await;
    open_stops(&cx.gate);
    held.go.add_permits(10);
    let err = issue.await.unwrap().expect_err("overtaken by the unpair");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    unpair.await.unwrap().expect("the unpair completes");
    let now = h.grant_for(&x).unwrap();
    assert!(
        now.is_none_or(|g| g.status != GrantStatus::Active),
        "no active grant for an unpaired peer"
    );
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1, "no grant.issue sent");
    cx.daemon.shutdown().await;
}

#[cfg(unix)]
fn find_audit_dir(dir: &Path) -> Option<std::path::PathBuf> {
    for e in std::fs::read_dir(dir).ok()? {
        let p = e.ok()?.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "audit") {
                return Some(p);
            }
            if let Some(f) = find_audit_dir(&p) {
                return Some(f);
            }
        }
    }
    None
}

/// A failure after the store wrote the grant (the audit entry) leaves the
/// stored active grant named by the peer's pointer, so B can see and revoke
/// it; nothing of it is undone.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_the_store_leaves_the_grant_named_and_nothing_undone() {
    use std::os::unix::fs::PermissionsExt;
    let cx = commit_env("5a-after-store", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    h.revoke_grant(&x, "setup").await.unwrap();
    until_b("setup revoke ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    let drops = cx.fake.dropped_peers().len();
    let audit = find_audit_dir(&cx.b_dir).expect("audit dir");
    let mode = std::fs::metadata(&audit).unwrap().permissions();
    std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o500)).unwrap();
    let r = h.issue_grant(&x, &common::tied(None, auto_spec())).await;
    std::fs::set_permissions(&audit, mode).unwrap();
    assert!(r.is_err(), "the audit failure fails the issue");
    let active: Vec<_> = h
        .orchestrator()
        .store()
        .grants()
        .unwrap()
        .into_iter()
        .filter(|g| g.requester == x && g.status == GrantStatus::Active)
        .map(|g| g.grant_id.to_string())
        .collect();
    assert_eq!(active.len(), 1, "the grant is stored");
    assert_eq!(grant_pointer(&h, &x).as_deref(), Some(active[0].as_str()));
    assert_eq!(cx.fake.dropped_peers().len(), drops, "the identity stays");
    // B can revoke it.
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Revoked
    );
    cx.daemon.shutdown().await;
}

/// A failed REVISION of an active grant keeps the grant ID, so what the
/// attempt undoes must never include the pointer it did not write: when the
/// runtime cannot provision the peer, the stored grant keeps its pointer and
/// its runtime identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_that_fails_to_provision_keeps_the_pointer_and_the_identity() {
    let cx = commit_env("5a-prov-rev", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let pointer = grant_pointer(&h, &x);
    assert_eq!(pointer.as_deref(), Some(before.grant_id.as_str()));
    let drops = cx.fake.dropped_peers().len();
    cx.fake.set_provision_fails(true);
    let spec = common::tied(Some(before.clone()), auto_spec());
    assert!(h.issue_grant(&x, &spec).await.is_err());
    cx.fake.set_provision_fails(false);
    assert_eq!(grant_pointer(&h, &x), pointer, "the pointer is kept");
    let now = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(
        (now.grant_id, now.status),
        (before.grant_id, GrantStatus::Active)
    );
    assert_eq!(cx.fake.dropped_peers().len(), drops, "the identity stays");
    cx.daemon.shutdown().await;
}

/// Same, when the read of the old pointer fails before anything is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_whose_pointer_read_fails_keeps_the_pointer_and_the_identity() {
    let cx = commit_env("5a-ptr-rev", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let pointer = grant_pointer(&h, &x);
    assert_eq!(pointer.as_deref(), Some(before.grant_id.as_str()));
    let drops = cx.fake.dropped_peers().len();
    cx.faults.fail_issue_meta_once();
    let spec = common::tied(Some(before.clone()), auto_spec());
    assert!(h.issue_grant(&x, &spec).await.is_err());
    assert_eq!(grant_pointer(&h, &x), pointer, "the pointer is kept");
    let now = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(
        (now.grant_id, now.status),
        (before.grant_id, GrantStatus::Active)
    );
    assert_eq!(cx.fake.dropped_peers().len(), drops, "the identity stays");
    cx.daemon.shutdown().await;
}

/// A revision that is not newer than the stored one is not stored: the
/// issue says `stale_revision`, the pointer and the stored grant stay, and
/// nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_whose_revision_is_not_newer_is_refused_stale_revision() {
    let cx = commit_env("5a-stale", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let before = h.grant_for(&x).unwrap().unwrap();
    let pointer = grant_pointer(&h, &x);
    cx.faults.hold_point("issue_before_store");
    let issue = {
        let (h, x) = (h.clone(), x.clone());
        let spec = common::tied(Some(before.clone()), auto_spec());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    until_b("the issue waits before the store", || {
        cx.faults
            .command_log()
            .contains(&"start:issue_before_store".to_owned())
    })
    .await;
    // A newer revision lands meanwhile (a revocation's retry would).
    let mut newer = before.clone();
    newer.revision += 10;
    assert!(h.orchestrator().store().put_grant(&newer).unwrap());
    cx.faults.release_point("issue_before_store");
    let err = issue.await.unwrap().expect_err("not newer: refused");
    assert_eq!(err.code(), Some("stale_revision"), "{err}");
    assert_eq!(h.grant_for(&x).unwrap().unwrap().revision, newer.revision);
    assert_eq!(grant_pointer(&h, &x), pointer);
    assert_eq!(count_kind(&h, &x, "grant.issue"), 1, "nothing sent");
    cx.daemon.shutdown().await;
}

/// With the clock standing still, the revoked grant carries the very time
/// the issue began at, so only the epoch tells that the revoke came after:
/// an issue held at provisioning when a revoke commits and finishes is still
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_epoch_alone_refuses_an_issue_when_the_clock_stands_still() {
    let mut cx = commit_env("5a-epoch", 1, false).await;
    let x = cx.peers[0].id.clone();
    cx.daemon.kill().await;
    let clock = batonly_connector::clock::ManualClock::new(Timestamp::now());
    let mut o = DaemonOptions::new(cx.b_dir.clone(), agents(), Arc::new(cx.fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    o.faults = Some(Arc::clone(&cx.faults));
    o.clock = Arc::new(clock);
    cx.daemon = Daemon::start(o).unwrap();
    assert!(cx.daemon.wait_ready(T).await, "daemon reconciled");
    let h = cx.daemon.handle();
    let before = h.grant_for(&x).unwrap().unwrap();
    let held = hold_provisioning(&cx.fake);
    let spec = common::tied(Some(before.clone()), auto_spec());
    let issue = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.issue_grant(&x, &spec).await })
    };
    reached(&held).await;
    open_stops(&cx.gate);
    h.revoke_grant(&x, "incident").await.unwrap();
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    held.go.add_permits(10);
    let err = issue.await.unwrap().expect_err("refused");
    assert_eq!(err.code(), Some("superseded"), "{err}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Revoked
    );
    cx.daemon.shutdown().await;
}

/// A new issue queued in this run is not refused because its row is dated
/// before the revoke's time (the wall clock stepped back): inside one run
/// the epoch decides, not the clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_issue_is_not_refused_when_the_clock_stepped_back() {
    let cx = commit_env("5a-clock", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    let revoked_at = h.grant_for(&x).unwrap().unwrap().issued_at.unix_millis();
    let body = new_grant_body(&cx.b_dir, &x);
    let n = h
        .wire()
        .enqueue_command(&body, Timestamp::from_unix_millis(revoked_at - 1))
        .unwrap();
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Active
    );
    cx.daemon.shutdown().await;
}

/// The replay test with the first run's wall clock `offset_ms` away from the
/// second run's. Positive: the clock stepped back across the restart, so the
/// started command's row is dated after the second run's start. The revoke
/// is dated after the row in both.
#[allow(clippy::many_single_char_names)]
async fn replay_with_clock(name: &str, offset_ms: i64) -> (Value, GrantStatus) {
    let mut cx = commit_env(name, 2, false).await;
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    cx.daemon.kill().await;
    let c0 = Timestamp::now().unix_millis() + offset_ms;
    let at = |s: i64| Timestamp::from_unix_millis(c0 + s * 1000);
    let clock = batonly_connector::clock::ManualClock::new(at(0));
    let mut o = DaemonOptions::new(cx.b_dir.clone(), agents(), Arc::new(cx.fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    o.faults = Some(Arc::clone(&cx.faults));
    o.sharing.multiple_requesters = true;
    o.clock = Arc::new(clock.clone());
    cx.daemon = Daemon::start(o).unwrap();
    assert!(cx.daemon.wait_ready(T).await, "daemon reconciled");
    let h = cx.daemon.handle();
    h.revoke_grant(&x, "setup").await.unwrap();
    until_b("setup revoke ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    clock.set(at(10));
    let first_body = new_grant_body(&cx.b_dir, &x);
    let second_body = new_grant_body(&cx.b_dir, &x);
    let first = h.wire().enqueue_command(&first_body, at(5)).unwrap();
    let v = result_of(&h, first).await;
    assert_eq!(v["ok"], true, "{v}");
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await });
    }
    reached(&held).await;
    // The row is dated 20 s: the daemon's clock reads that time when it is
    // queued (a confirmed command dated after now lapses).
    clock.set(at(20));
    let second = h.wire().enqueue_command(&second_body, at(20)).unwrap();
    until_b("the command started and waits", || {
        running_marks(&h).0.contains(&second.to_string())
    })
    .await;
    clock.set(at(30));
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    let revoked = h.grant_for(&x).unwrap().unwrap();
    assert_eq!(revoked.status, GrantStatus::Revoked);
    assert_eq!(revoked.issued_at.unix_millis(), at(30).unix_millis());
    drop(h);
    cx.daemon.kill().await;
    cx.fake.set_provision_gate(None);
    // The restarted daemon's clock reads a moment after the revoke, in the
    // same stepped time as the queued row (a confirmed command dated far
    // from now lapses before the revoke epoch is judged).
    let mut o = DaemonOptions::new(cx.b_dir.clone(), agents(), Arc::new(cx.fake.clone()));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.test_commands = true;
    o.faults = Some(Arc::clone(&cx.faults));
    o.sharing.multiple_requesters = true;
    o.clock = Arc::new(batonly_connector::clock::ManualClock::new(at(31)));
    cx.daemon = Daemon::start(o).unwrap();
    assert!(cx.daemon.wait_ready(T).await, "daemon reconciled");
    let h = cx.daemon.handle();
    let v = result_of(&h, second).await;
    let status = h.grant_for(&x).unwrap().unwrap().status;
    cx.daemon.shutdown().await;
    (v, status)
}

/// A replayed started issue is refused after a revoke when the wall clock
/// stepped forward across the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replay_is_refused_when_the_clock_stepped_forward_across_the_restart() {
    let (v, status) = Box::pin(replay_with_clock("5a-fwd", -7_200_000)).await;
    assert_eq!(v["code"], "superseded", "{v}");
    assert_eq!(status, GrantStatus::Revoked);
}

/// And when it stepped back across the restart: a replay is decided by the
/// command's number, not by the clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replay_is_refused_when_the_clock_stepped_back_across_the_restart() {
    let (v, status) = Box::pin(replay_with_clock("5a-back", 7_200_000)).await;
    assert_eq!(v["code"], "superseded", "{v}");
    assert_eq!(status, GrantStatus::Revoked);
}

/// A replayed issue queued after the revoke is granted (the revoke is not
/// after it), and one the peer's newer active grant would make a base
/// mismatch is not refused as superseded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_issue_queued_after_the_revoke_is_granted() {
    let mut cx = commit_env("5a-after-revoke", 1, false).await;
    let h = cx.daemon.handle();
    let x = cx.peers[0].id.clone();
    let revoke = queue_command(&h, &revoke_body(&x));
    open_stops(&cx.gate);
    assert_eq!(result_of(&h, revoke).await["ok"], true);
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    let revoked_at = h.grant_for(&x).unwrap().unwrap().issued_at.unix_millis();
    let held = hold_provisioning(&cx.fake);
    let n = h
        .wire()
        .enqueue_command(
            &new_grant_body(&cx.b_dir, &x),
            Timestamp::from_unix_millis(revoked_at + 10),
        )
        .unwrap();
    reached(&held).await;
    assert!(h.wire().command_result(n).unwrap().is_none());
    drop(h);
    cx.daemon.kill().await;
    cx.fake.set_provision_gate(None);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, true).await;
    let h = cx.daemon.handle();
    let v = result_of(&h, n).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Active
    );
    cx.daemon.shutdown().await;
}

/// A replayed started issue that is the highest-numbered command, with the
/// revoke made directly (not as a command), is refused after the restart:
/// the replay comparison includes the highest number itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_highest_numbered_replayed_issue_is_refused_after_a_direct_revoke() {
    let mut cx = commit_env("5a-p2", 2, false).await;
    let h = cx.daemon.handle();
    let (x, y) = (cx.peers[0].id.clone(), cx.peers[1].id.clone());
    h.revoke_grant(&x, "setup").await.unwrap();
    until_b("setup revoke ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    // Both bodies are built before the first command is queued: once it has
    // run, X has a live grant and a body built then is tied to it, not new.
    let first_body = new_grant_body(&cx.b_dir, &x);
    let second_body = new_grant_body(&cx.b_dir, &x);
    let first = queue_command(&h, &first_body);
    assert_eq!(result_of(&h, first).await["ok"], true);
    let held = hold_provisioning(&cx.fake);
    let spec_y = common::tied(h.grant_for(&y).unwrap(), auto_spec());
    {
        let (h, y) = (h.clone(), y.clone());
        tokio::spawn(async move { h.issue_grant(&y, &spec_y).await });
    }
    reached(&held).await;
    let second = queue_command(&h, &second_body);
    until_b("the command started and waits", || {
        running_marks(&h).0.contains(&second.to_string())
    })
    .await;
    let revoke = {
        let (h, x) = (h.clone(), x.clone());
        tokio::spawn(async move { h.revoke_grant(&x, "probe").await })
    };
    open_stops(&cx.gate);
    tokio::time::timeout(T, revoke)
        .await
        .expect("the direct revoke returned")
        .unwrap()
        .unwrap();
    assert_eq!(
        h.wire().last_command_n().unwrap(),
        second,
        "the started issue is the highest command number"
    );
    until_b("the revoke job ended", || {
        h.orchestrator().revocation_jobs() == 0
    })
    .await;
    drop(h);
    cx.daemon.kill().await;
    cx.fake.set_provision_gate(None);
    cx.daemon = start_b_commit(&cx.b_dir, &cx.fake, &cx.faults, true).await;
    let h = cx.daemon.handle();
    let v = result_of(&h, second).await;
    assert_eq!(v["code"], "superseded", "{v}");
    assert_eq!(
        h.grant_for(&x).unwrap().unwrap().status,
        GrantStatus::Revoked
    );
    cx.daemon.shutdown().await;
}

// ---------- B's own key change: steps 0 to 6e (#279 PR 2) ----------

#[allow(clippy::many_single_char_names)]
mod own_rotation_b {
    use super::*;
    use batonly_connector::daemon::own_rotation::Stage;
    use batonly_connector::daemon::supervise::Faults;
    use batonly_connector::daemon::{DaemonHandle, Ended, wait_for_end};
    use batonly_core::crypto::{DeviceIdentity, DeviceKey};

    /// The daemons here run on [`common::test_now`]: a wall clock that
    /// never goes back (a time sync's step back holds it still) and never
    /// falls behind the wall clock, so a command `submit_command` stamped
    /// with the wall clock is never dated after the daemon's now and
    /// refused `lapsed` (train 162).
    #[test]
    fn the_test_clock_never_goes_back_nor_behind_the_wall_clock() {
        let last = std::sync::atomic::AtomicI64::new(i64::MIN);
        assert_eq!(common::never_back(&last, 1_000), 1_000);
        // A step back of 2.47 s (train 115): held still until caught up.
        assert_eq!(common::never_back(&last, 1_000 - 2_470), 1_000);
        assert_eq!(common::never_back(&last, 999), 1_000);
        assert_eq!(common::never_back(&last, 1_001), 1_001);
        // A step forward: followed at once, so a row stamped with the wall
        // clock after it is not dated after now.
        assert_eq!(common::never_back(&last, 61_001), 61_001);
        for _ in 0..1_000 {
            let stamped = Timestamp::now().unix_millis();
            assert!(common::test_now().unix_millis() >= stamped);
        }
    }

    /// A relay, B's and A's data directories paired, B's old key (to act as
    /// the thief or to check the wipe), and fault points.
    struct Rot {
        relay: Option<Relay>,
        b: DeviceId,
        a: DeviceId,
        old_key: DeviceKey,
        fake: FakeAdapter,
        faults: Arc<Faults>,
        // Last, so the folders go after everything that has them open.
        b_dir: common::Scratch,
        a_dir: common::Scratch,
    }

    async fn env(name: &str) -> Rot {
        watchdog();
        let relay = Relay::start().await;
        let (b_dir, a_dir) = (scratch(&format!("{name}-b")), scratch(&format!("{name}-a")));
        let (b, a) = pair(&relay, &b_dir, &a_dir).await;
        let (id, _) = DataDir::new(&b_dir).identity(common::test_now()).unwrap();
        Rot {
            relay: Some(relay),
            b_dir,
            a_dir,
            b,
            a,
            old_key: DeviceKey::from_seed(&id.device.seed()),
            fake: FakeAdapter::new(caps(), Arc::new(common::MonotonicClock)),
            faults: Faults::new(),
        }
    }

    fn options(r: &Rot) -> DaemonOptions {
        options_on(r, Arc::new(common::MonotonicClock))
    }

    /// [`options`] on `clock`. The default is [`common::MonotonicClock`]:
    /// the keys are made on it too (`pair`, `env`), so a host time sync
    /// stepping the wall clock back between the pairing and a rotation
    /// cannot make the rotation's own clock check refuse (train 115).
    fn options_on(r: &Rot, clock: Arc<dyn batonly_connector::clock::Clock>) -> DaemonOptions {
        let mut o = DaemonOptions::new(r.b_dir.clone(), agents(), Arc::new(r.fake.clone()));
        o.clock = clock;
        o.tick = Duration::from_millis(100);
        o.orchestrator.ready_poll = Duration::from_millis(10);
        o.test_commands = true;
        o.faults = Some(Arc::clone(&r.faults));
        // The steps before 3a and 3b are driven by the tests' own stand-ins
        // unless a test lets the key change task send by itself.
        r.faults.hold_rotation_send(true);
        r.faults.hold_rotation_supersede(true);
        o
    }

    /// Start B and wait until it is connected.
    async fn start(r: &Rot) -> Daemon {
        let d = Daemon::start(options(r)).unwrap();
        assert!(d.wait_ready(T).await, "daemon reconciled");
        assert!(d.wait_connected(T).await, "daemon connected");
        d
    }

    /// Start B without waiting for a connection.
    async fn start_quiet(r: &Rot) -> Daemon {
        let d = Daemon::start(options(r)).unwrap();
        assert!(d.wait_ready(T).await, "daemon reconciled");
        d
    }

    fn wire(b_dir: &Path) -> batonly_connector::daemon::wire::WireStore {
        batonly_connector::daemon::wire::WireStore::open(
            &batonly_connector::daemon::connector_dir(b_dir).join("wire.sqlite"),
        )
        .unwrap()
    }

    fn stored_id(b_dir: &Path) -> DeviceId {
        let ks = DataDir::new(b_dir).key_store().unwrap();
        DeviceIdentity::stored_device_id(&ks).unwrap().unwrap()
    }

    /// Advance until `want` is the stage, or panic naming `what`.
    async fn until_stage(h: &DaemonHandle, what: &str, want: Stage) {
        let deadline = tokio::time::Instant::now() + T;
        loop {
            let s = h.rotation_advance().await.unwrap();
            if s == want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}: stage {s:?}, wanted {want:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn markers(h: &DaemonHandle) -> batonly_connector::daemon::own_rotation::Wrapper {
        h.rotation_status().unwrap().unwrap().markers
    }

    /// Begin, register and allowlist, queue the notices (PR 3's step 3b,
    /// stood in for), and wait for the relay to take every one.
    async fn begin_and_send(h: &DaemonHandle) {
        h.rotation_begin().await.unwrap();
        until_stage(h, "the new ID allowlisted", Stage::NeedsSend).await;
        assert!(h.rotation_queue_for_test().unwrap() > 0);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
    }

    /// An A that has not applied anything: connected as A, to read its
    /// allowlist and mailbox.
    async fn a_allowlist(r: &Rot) -> Vec<String> {
        let mut a = A::open(&r.a_dir).await;
        a.client.peers_list().await.unwrap()
    }

    // The CLI's ops (#279, PR 4a): begin with who confirmed, read, refuse
    // what the core refuses, discard before anything was sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_identity_ops_begin_read_exclude_and_discard_a_rotation() {
        let r = env("rot-ops").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let ask = |body: Value| super::queued(&r.b_dir, body);
        // Nothing under way: no rotation, and nothing to discard or exclude.
        let v = ask(json!({"op": "identity.rotation"})).await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["rotation"].is_null() && v["record"].is_null(), "{v}");
        let v = ask(json!({"op": "identity.discard"})).await;
        assert_eq!(v["code"], "no_rotation", "{v}");
        let v = ask(json!({"op": "identity.exclude", "confirmed": true, "peer": r.a})).await;
        assert_eq!(v["code"], "no_rotation", "{v}");
        let v = ask(json!({"op": "identity.exclude", "confirmed": true})).await;
        assert_eq!(v["code"], "no_peer_named", "{v}");
        // Starting one is a dialog op: without the person's yes it is
        // refused before it runs, and nothing was begun.
        // The file's `submit_command` adds the yes; this sends it as given.
        let v = match batonly_connector::daemon::submit_command(
            &r.b_dir,
            &json!({"op": "identity.rotate"}),
            T,
        )
        .await
        .unwrap()
        {
            CommandOutcome::Done(v) => refusal_shape(v),
            CommandOutcome::Queued(st) => panic!("not run: {st:?}"),
        };
        assert_eq!(v["code"], "not_confirmed", "{v}");
        assert!(h.rotation_status().unwrap().is_none());
        // With it, and who confirmed, kept without control characters.
        let v = ask(json!({
            "op": "identity.rotate", "confirmed": true,
            "confirmed_by": "terminal user sam\u{1b}[2J",
        }))
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["rotation"]["old"], json!(r.b), "{v}");
        assert_eq!(
            markers(&h).confirmed_by.as_deref(),
            Some("terminal user sam[2J")
        );
        // Read: the requester, not yet sent anything.
        let v = ask(json!({"op": "identity.rotation"})).await;
        assert_eq!(v["rotation"]["peers"][0]["peer"], json!(r.a), "{v}");
        assert_eq!(v["rotation"]["peers"][0]["can_exclude"], true, "{v}");
        assert!(v["rotation"].get("phase").is_some(), "{v}");
        // Discard: nothing was sent (the test holds step 3), so it is thrown
        // away and the pending key is gone.
        let v = ask(json!({"op": "identity.discard"})).await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(h.rotation_status().unwrap().is_none());
        daemon.shutdown().await;
    }

    // The whole run, with what it leaves on the relay and on A.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_rotation_wipes_the_old_id_promotes_and_exits_for_the_new_key() {
        let r = env("rot-full").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let old = r.b.clone();
        assert!(a_allowlist(&r).await.contains(&old.to_string()));

        // Steps 0 and 1: the pending key, the new ID registered, A allowlisted.
        let st = h.rotation_begin().await.unwrap();
        assert_eq!(st.old, old);
        until_stage(&h, "the new ID allowlisted", Stage::NeedsSend).await;
        let new = h.rotation_status().unwrap().unwrap().new;
        assert!(h.rotation_status().unwrap().unwrap().peers[0].allowed);
        // Nothing about the old identity changed yet; B serves as before.
        assert_eq!(h.device_id(), old);
        assert_eq!(stored_id(&r.b_dir), old);
        assert!(daemon.wait_connected(Duration::from_millis(1)).await);

        // Steps 3b (stood in for) and 4: the relay takes the notice.
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        until_b("the notice taken", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;

        // 6a is PR 3's: without it nothing irreversible runs.
        assert_eq!(
            h.rotation_advance().await.unwrap(),
            Stage::AwaitingSupersede
        );
        // Step 5 ran on the relay loop's session before that.
        assert!(h.rotation_drains() >= 1);
        assert!(!markers(&h).old_session_closed);
        assert!(!markers(&h).wipe_sent);
        assert!(daemon.wait_connected(Duration::from_millis(1)).await);

        // The switch.
        h.rotation_supersede_done_for_test().unwrap();
        until_stage(&h, "promoted", Stage::Promoted).await;
        let m = markers(&h);
        assert!(m.final_check_passed && m.old_session_closed && m.wipe_sent);
        assert!(m.wipe_done && !m.wipe_failed && m.promoted);
        assert_eq!(stored_id(&r.b_dir), new);
        // Step 7: the connector asks to exit for the service manager.
        let ended = tokio::time::timeout(T, wait_for_end(&daemon, std::future::pending::<()>()))
            .await
            .unwrap();
        assert_eq!(ended, Ended::Rotated);
        daemon.shutdown().await;

        // The old ID is off A's allowlist (the wipe), and A has not allowed
        // the new one yet (it applies the notice itself).
        let list = a_allowlist(&r).await;
        assert!(!list.contains(&old.to_string()), "{list:?}");
        // S-9: a thief with the old key registers the wiped ID again, and
        // cannot send to A: no requester's allowlist names it.
        {
            use batonly_core::envelope::{Payload, SealParams, new_envelope_id, seal_payload};
            let (mut thief, _) = Client::connect(
                &r.relay.as_ref().unwrap().url(),
                r.old_key.signing_key(),
                &ClientOptions::default(),
            )
            .await
            .unwrap();
            let now = common::test_now();
            let env = seal_payload(
                &SealParams {
                    sender: &r.old_key,
                    to: &r.a,
                    recipient_enc_pk: &a_current_key(&r.a_dir).public_key().unwrap(),
                    id: new_envelope_id(now).unwrap(),
                    ts: u64::try_from(now.unix_millis()).unwrap(),
                    ttl: 3600,
                },
                &Payload::new(1, "peer.ping", serde_json::Map::new()),
            )
            .unwrap()
            .to_value();
            let Err(ClientError::Relay { code, .. }) = thief.push(&env, None).await else {
                panic!("the old ID could send to A after the wipe");
            };
            assert_eq!(code.as_str(), "relay.not_allowed");
            thief.close().await;
        }
        // The notice sealed by the old key is still in A's mailbox.
        let mut a = A::open(&r.a_dir).await;
        let a_dir = r.a_dir.clone();
        let want = new.clone();
        a.until("A applies the key change", |_| {
            DataDir::new(&a_dir).load_peer(&want).unwrap().is_some()
        })
        .await;
        assert!(DataDir::new(&r.a_dir).load_peer(&old).unwrap().is_none());

        // The restart is the normal path: the new identity, connected, no
        // second exit, nothing signs in as the old ID.
        let again = start(&r).await;
        assert_eq!(again.handle().device_id(), new);
        let ended = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_end(&again, std::future::pending::<()>()),
        )
        .await;
        assert!(ended.is_err(), "a second exit after the restart");
        assert!(markers(&again.handle()).promoted);
        again.shutdown().await;
    }

    /// Run the flow from a connector that was killed at `point` (held, then
    /// the connector stopped as a crash would): the restart finishes the
    /// rotation exactly once and ends on the new key.
    async fn crash_at(point: &str, name: &str) -> (Rot, DeviceId) {
        let r = env(name).await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        let new = h.rotation_status().unwrap().unwrap().new;
        r.faults.hold_point(point);
        h.rotation_supersede_done_for_test().unwrap();
        // The held step is reached from the ticker or from here.
        let h2 = h.clone();
        let bg = tokio::spawn(async move {
            let _ = h2.rotation_advance().await;
        });
        until_b(&format!("{point} reached"), || {
            r.faults.command_log().contains(&format!("start:{point}"))
        })
        .await;
        // A crash ends the work in flight too.
        bg.abort();
        daemon.kill().await;
        r.faults.release_point(point);
        // The restart: the old key may still be the identity (the rotation
        // goes on and ends with the exit), or the new one already is.
        let again = start_quiet(&r).await;
        until_b("the key change is finished", || {
            again
                .handle()
                .rotation_status()
                .ok()
                .flatten()
                .is_some_and(|s| s.markers.promoted)
        })
        .await;
        assert_eq!(stored_id(&r.b_dir), new, "{point}");
        let m = markers(&again.handle());
        assert!(
            m.wipe_done && !m.wipe_failed && m.old_session_closed,
            "{point}"
        );
        assert!(m.wipe_tries <= 1, "{point}: the wipe went once: {m:?}");
        again.shutdown().await;
        // And one more restart, as the service manager does: the new key,
        // connected, nothing left to do.
        let last = start(&r).await;
        assert_eq!(last.handle().device_id(), new, "{point}");
        assert_eq!(
            last.handle().rotation_advance().await.unwrap(),
            Stage::Promoted
        );
        last.shutdown().await;
        (r, new)
    }

    // S-5 (E3): `final_check_passed` set, `old_session_closed` not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_after_the_final_check_checks_again_and_finishes() {
        crash_at("rotation_final_check", "rot-c-final").await;
    }

    // S-5: `old_session_closed` set, `wipe_sent` not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_after_the_old_session_closed_never_signs_in_as_the_old_id_again() {
        // The restart must not connect as the old ID: it does not connect
        // at all before it has finished and exited.
        let r = env("rot-c-closed").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        let h2 = h.clone();
        let bg = tokio::spawn(async move {
            let _ = h2.rotation_advance().await;
        });
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        assert!(markers(&h).old_session_closed && !markers(&h).wipe_sent);
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_session_closed");
        let again = start_quiet(&r).await;
        assert!(
            !again.wait_connected(Duration::from_secs(2)).await,
            "signed in as the old ID after its session was closed"
        );
        until_b("finished", || markers(&again.handle()).promoted).await;
        assert!(markers(&again.handle()).wipe_done);
        again.shutdown().await;
    }

    // S-5: `wipe_sent` set, not `wipe_done`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_after_the_wipe_was_sent_repeats_it_on_a_dedicated_connection() {
        crash_at("rotation_wipe_sent", "rot-c-wsent").await;
    }

    // S-5 (E2): `wipe_done` set, key store not promoted: promoted at start,
    // before the identity is loaded and before any relay session, and the
    // wipe is not repeated.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_after_the_wipe_promotes_at_start_before_any_relay_session() {
        let r = env("rot-c-wdone").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        let new = h.rotation_status().unwrap().unwrap().new;
        r.faults.hold_point("rotation_wipe_recorded");
        h.rotation_supersede_done_for_test().unwrap();
        let h2 = h.clone();
        let bg = tokio::spawn(async move {
            let _ = h2.rotation_advance().await;
        });
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_wipe_recorded".to_owned())
        })
        .await;
        assert!(markers(&h).wipe_done);
        assert_eq!(stored_id(&r.b_dir), h.device_id(), "not promoted yet");
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_wipe_recorded");
        let again = start_quiet(&r).await;
        // Promoted by the start itself: this process holds the new key.
        assert_eq!(stored_id(&r.b_dir), new);
        assert_eq!(again.handle().device_id(), new);
        until_b("promoted recorded", || markers(&again.handle()).promoted).await;
        assert_eq!(markers(&again.handle()).wipe_tries, 1, "no second wipe");
        // No exit: this process already holds the new key.
        assert!(
            tokio::time::timeout(
                Duration::from_secs(1),
                wait_for_end(&again, std::future::pending::<()>())
            )
            .await
            .is_err()
        );
        again.shutdown().await;
    }

    // S-5: the key store promoted, `promoted` not recorded: the key store
    // is the truth.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_after_the_key_store_promoted_goes_by_the_key_store() {
        crash_at("rotation_key_store_promoted", "rot-c-ks").await;
    }

    // S-29 (R2-5), mutation 27: the wipe fails 3 times, the rotation
    // promotes anyway, `old_id_not_purged` stays, no retry afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wipe_that_fails_three_times_does_not_hold_the_promotion() {
        let mut r = env("rot-wipe-fail").await;
        // The connector's log goes to a file this test reads (a statement
        // about security, asserted below).
        let log = r.b_dir.join("connector-test.log");
        batonly_core::log::install_file(&log, batonly_core::log::CONNECTOR_ROTATION, true).unwrap();
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        let new = h.rotation_status().unwrap().unwrap().new;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_advance().await });
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        // The relay goes away: the wipe cannot be sent.
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        r.faults.release_point("rotation_session_closed");
        let _ = bg.await;
        until_stage(&h, "promoted without the wipe", Stage::Promoted).await;
        let m = markers(&h);
        assert!(m.wipe_failed && !m.wipe_done && m.promoted, "{m:?}");
        assert_eq!(m.wipe_tries, 3);
        assert!(m.not_purged.contains(&r.b), "kept for good: {m:?}");
        assert_eq!(stored_id(&r.b_dir), new);
        assert!(h.rotation_status().unwrap().unwrap().old_id_not_purged);
        // The log line carries the plan's wording.
        let text = std::fs::read_to_string(&log).unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("old_id_not_purged"))
            .expect("the wipe failure is logged");
        assert!(
            line.contains(batonly_connector::daemon::own_rotation::OLD_ID_NOT_PURGED),
            "{line}"
        );
        for needed in [
            "old_id_not_purged",
            "keeps its place on every requester's allowlist",
            "so whoever holds the old key can still send to a requester that has not applied the change",
            "remove the pair",
            "remove those pairs by hand",
        ] {
            assert!(line.contains(needed), "{needed}: {line}");
        }
        daemon.shutdown().await;
        // Every later start still says so, and does not try again.
        let again = start_quiet(&r).await;
        assert!(
            again
                .handle()
                .rotation_status()
                .unwrap()
                .unwrap()
                .old_id_not_purged
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(markers(&again.handle()).wipe_tries, 3);
        again.shutdown().await;
    }

    // Mutation 3, 18: a peer that is not accepted yet (paired meanwhile)
    // stops the switch at 6b: nothing irreversible, the old ID still
    // registered and connected, no wipe.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_device_paired_before_the_switch_stops_it_at_the_final_check() {
        let r = env("rot-6b").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_drained");
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_advance().await });
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_drained".to_owned())
        })
        .await;
        // 6a is marked done only once a pass waits at the point, before
        // its read of the record: a pass that went by the point before the
        // hold and read the record after the mark would go on to the
        // switch by itself, and the point would never be reached (#1354).
        h.rotation_supersede_done_for_test().unwrap();
        // Another requester pairs now.
        let a2 = DeviceIdentity::generate(common::test_now()).unwrap();
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.device_id = a2.device.device_id();
        pin.record.enc_key = a2.enc_keys.current_statement().clone();
        dd.save_peer(&pin).unwrap();
        r.faults.release_point("rotation_drained");
        // The held call (the ticker's or this one) goes on to the switch
        // with the pins it read before the pairing: the final check under
        // the locks reads them again and stops it.
        let _ = bg.await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let m = markers(&h);
        assert!(
            !m.final_check_passed && !m.old_session_closed && !m.wipe_sent,
            "{m:?}"
        );
        assert_eq!(stored_id(&r.b_dir), h.device_id());
        assert!(daemon.wait_connected(Duration::from_millis(1)).await);
        // The new peer is allowlisted and sent the notice first.
        until_stage(&h, "the new peer needs the notice", Stage::NeedsSend).await;
        daemon.shutdown().await;
    }

    // S-8: unpairing during the rotation: it no longer waits for that peer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unpairing_a_peer_during_the_rotation_lets_it_go_on() {
        let r = env("rot-unpair").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        h.unpair(&r.a).await.unwrap();
        assert!(h.rotation_status().unwrap().unwrap().peers.is_empty());
        h.rotation_supersede_done_for_test().unwrap();
        until_stage(&h, "promoted without that peer", Stage::Promoted).await;
        // The relay recorded at the start of the key change is the wipe's
        // address although no peer names one any more (P2-3).
        let m = markers(&h);
        assert!(m.wipe_done && !m.wipe_failed, "{m:?}");
        daemon.shutdown().await;
    }

    // Mutation 14: a refusal of the notice is unknown, never acceptance. A
    // peer that never allowed the old ID answers `relay.not_allowed`; the
    // rotation waits, shows it, and goes on only when the user excludes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_notice_is_not_acceptance_and_exclude_lets_it_go_on() {
        let r = env("rot-refused").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        // A second pin whose device never allowed B's old ID.
        let a2 = DeviceIdentity::generate(common::test_now()).unwrap();
        let a2_id = a2.device.device_id();
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.device_id = a2_id.clone();
        pin.record.enc_key = a2.enc_keys.current_statement().clone();
        dd.save_peer(&pin).unwrap();
        h.reload_peers();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_queue_for_test().unwrap(), 2);
        until_b("the refusal is recorded", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .any(|p| p.peer == a2_id && p.refused_unknown)
        })
        .await;
        h.rotation_supersede_done_for_test().unwrap();
        let st = h.rotation_status().unwrap().unwrap();
        assert!(!st.peers.iter().find(|p| p.peer == a2_id).unwrap().accepted);
        assert_eq!(h.rotation_advance().await.unwrap(), Stage::AwaitingPush);
        assert!(!markers(&h).final_check_passed);
        // The user stops waiting for it.
        h.rotation_exclude(&a2_id).unwrap();
        until_stage(&h, "promoted", Stage::Promoted).await;
        daemon.shutdown().await;
    }

    // S-15 (mutation 19, the "sent" variant): during steps 4 and 5 a
    // restart reconnects as the old ID and the rotation goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn before_the_old_session_is_closed_a_restart_reconnects_as_the_old_id() {
        let r = env("rot-s15").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        daemon.kill().await;
        // Sent in the key store, no mark: steps 4 and 5.
        let again = start(&r).await;
        let h = again.handle();
        assert_eq!(h.device_id(), r.b);
        until_b("the notice taken after the restart", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        again.shutdown().await;
    }

    // R929-5: the sign-in guard is asked again once the connection is up:
    // the mark written between the first ask and the connection ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_connection_made_as_the_mark_was_written_is_ended() {
        let r = env("rot-5").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        daemon.kill().await;
        // The restart: held between the guard's first ask and the connect's
        // second.
        r.faults.hold_point("relay_connected");
        let again = start_quiet(&r).await;
        until_b("the connection is up and held", || {
            r.faults
                .command_log()
                .contains(&"start:relay_connected".to_owned())
        })
        .await;
        // The mark is written now (as 6c would, with the pending key sent).
        again
            .handle()
            .rotation_edit_wrapper_for_test(|w| w.old_session_closed = true)
            .unwrap();
        r.faults.release_point("relay_connected");
        // The loop ended the connection it had just made: it never counts
        // as connected, and nothing is delivered on it.
        assert!(
            !again.wait_connected(Duration::from_secs(2)).await,
            "the connection made as the mark was written stayed up"
        );
        again.kill().await;
    }

    // R929-6: the marks of a finished rotation are gone when the next one
    // begins; the new one's old-ID session is not barred.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_rotation_starts_with_fresh_marks() {
        let (r, first_new) = crash_at("rotation_final_check", "rot-fresh").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        assert!(markers(&h).old_session_closed);
        let st = h.rotation_begin().await.unwrap();
        assert_eq!(st.old, first_new);
        assert!(!st.markers.old_session_closed && !st.markers.promoted);
        // Not barred: it stays connected as the (first rotation's new) ID.
        assert!(daemon.wait_connected(Duration::from_secs(2)).await);
        until_stage(&h, "the second one allowlists", Stage::NeedsSend).await;
        daemon.shutdown().await;
    }

    // Preflight: a paired device's rotated key waiting for B's re-check, and
    // a rotation already under way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn begin_refuses_while_a_recheck_waits_and_returns_the_one_under_way() {
        let r = env("rot-pre").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let other = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        h.wire()
            .set_meta(&format!("rotation/{other}"), "{}")
            .unwrap();
        let e = h.rotation_begin().await.unwrap_err();
        assert_eq!(e.code(), Some("rotation_recheck_waiting"), "{e}");
        assert!(h.rotation_status().unwrap().is_none());
        assert_eq!(stored_id(&r.b_dir), r.b);
        h.wire().delete_meta(&format!("rotation/{other}")).unwrap();
        let first = h.rotation_begin().await.unwrap();
        let second = h.rotation_begin().await.unwrap();
        assert_eq!(first.new, second.new);
        daemon.shutdown().await;
    }

    // R929-7: the daemon's own re-verification handler refuses once the
    // change is past "sent", without the CLI.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_daemon_refuses_to_answer_a_reverification_once_the_change_is_sent() {
        let r = env("rot-7").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let session: Uuid7 = "019a7a3e-7400-7000-8000-0000000000f7".parse().unwrap();
        // Before: the refusal is the re-verification's own (no session).
        let e = h.reverify_respond(&r.a, &session, true).unwrap_err();
        assert_ne!(e.code(), Some("key_rotation_running"), "{e}");
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        let e = h.reverify_respond(&r.a, &session, true).unwrap_err();
        assert_ne!(e.code(), Some("key_rotation_running"), "{e}: not sent yet");
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        let e = h.reverify_respond(&r.a, &session, true).unwrap_err();
        assert_eq!(e.code(), Some("key_rotation_running"), "{e}");
        daemon.shutdown().await;
    }

    // Step 5 reads the old mailbox on the relay loop's session, once per
    // switch; it is not done before the relay took every notice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_old_mailbox_is_read_to_the_end_before_the_switch_and_not_before_the_pushes() {
        let r = env("rot-drain").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_drains(), 0);
        assert!(!markers(&h).drained);
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        until_b("the notice taken", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        // Read once, whoever advances, and not again while 6a is awaited.
        until_stage(&h, "6a awaited", Stage::AwaitingSupersede).await;
        for _ in 0..5 {
            assert_eq!(
                h.rotation_advance().await.unwrap(),
                Stage::AwaitingSupersede
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(h.rotation_drains(), 1);
        assert!(markers(&h).drained);
        daemon.shutdown().await;
    }

    // A pin that cannot be read holds the rotation: it is never "not
    // paired", and nothing is sent while it is held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pin_that_cannot_be_read_holds_the_rotation() {
        let r = env("rot-held").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let ghost = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        let folder = r.b_dir.join("peers");
        std::fs::write(folder.join(format!("{ghost}.json")), b"not json").unwrap();
        h.rotation_begin().await.unwrap();
        for _ in 0..3 {
            assert_eq!(h.rotation_advance().await.unwrap(), Stage::Held);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            h.rotation_queue_for_test().unwrap(),
            0,
            "nothing queued while held"
        );
        assert!(!markers(&h).final_check_passed);
        // A pin file that vanishes is not an unpairing: still held.
        std::fs::remove_file(folder.join(format!("{ghost}.json"))).unwrap();
        for _ in 0..3 {
            assert_eq!(h.rotation_advance().await.unwrap(), Stage::Held);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Only the user's choice (here, to stop waiting for it) lets it go on.
        h.rotation_exclude(&ghost).unwrap();
        until_stage(&h, "no longer held", Stage::NeedsSend).await;
        daemon.shutdown().await;
    }

    // A peer excluded after it was allowlisted under the new ID is taken
    // off that allowlist.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_excluded_peer_is_taken_off_the_new_ids_allowlist() {
        let r = env("rot-unallow").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let a2 = DeviceIdentity::generate(common::test_now()).unwrap();
        let a2_id = a2.device.device_id();
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.device_id = a2_id.clone();
        pin.record.enc_key = a2.enc_keys.current_statement().clone();
        dd.save_peer(&pin).unwrap();
        h.reload_peers();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert!(
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.allowed)
        );
        // The user stops waiting for the second one before anything is sent.
        h.rotation_exclude(&a2_id).unwrap();
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        h.rotation_supersede_done_for_test().unwrap();
        until_stage(&h, "promoted", Stage::Promoted).await;
        daemon.shutdown().await;
        // The new ID's allowlist names A and not the excluded one.
        let (id, _) = DataDir::new(&r.b_dir).identity(common::test_now()).unwrap();
        let (mut c, _) = Client::connect(
            &r.relay.as_ref().unwrap().url(),
            id.device.signing_key(),
            &ClientOptions::default(),
        )
        .await
        .unwrap();
        let list = c.peers_list().await.unwrap();
        assert!(list.contains(&r.a.to_string()), "{list:?}");
        assert!(!list.contains(&a2_id.to_string()), "{list:?}");
        c.close().await;
    }

    // The resume path (`final_check_passed` found) goes through the switch
    // and its check, not around it: without 6a nothing is closed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_resumed_switch_still_needs_the_supersede_step() {
        let r = env("rot-nosup").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        h.rotation_edit_wrapper_for_test(|w| w.final_check_passed = true)
            .unwrap();
        // The first call (or the ticker's) runs the switch and stops at its
        // check; the marker is then not kept.
        for _ in 0..3 {
            let s = h.rotation_advance().await.unwrap();
            assert!(
                matches!(s, Stage::SwitchWaiting | Stage::AwaitingSupersede),
                "{s:?}"
            );
        }
        let m = markers(&h);
        assert!(
            !m.old_session_closed && !m.wipe_sent && !m.final_check_passed,
            "{m:?}"
        );
        assert!(daemon.wait_connected(Duration::from_millis(1)).await);
        daemon.shutdown().await;
    }

    // (7a, 7b) During the wipe the old ID's relay session is closed (no
    // keepalive can fail) and admission waits on the lock the switch holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn during_the_wipe_the_session_is_closed_and_admission_waits() {
        let r = env("rot-7ab").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_wipe_sent");
        h.rotation_supersede_done_for_test().unwrap();
        until_b("the wipe is about to be sent", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_wipe_sent".to_owned())
        })
        .await;
        // (a) the relay connection is closed, and stays closed.
        assert!(markers(&h).old_session_closed && markers(&h).wipe_sent);
        assert!(!daemon.wait_connected(Duration::from_secs(1)).await);
        // (b) nothing is admitted meanwhile: the admission lock is held.
        assert!(
            tokio::time::timeout(
                Duration::from_millis(500),
                h.orchestrator().admission_lock()
            )
            .await
            .is_err(),
            "admission was free during the wipe"
        );
        r.faults.release_point("rotation_wipe_sent");
        until_b("promoted", || markers(&h).promoted).await;
        // The lock is free again.
        drop(
            tokio::time::timeout(Duration::from_secs(5), h.orchestrator().admission_lock())
                .await
                .expect("the admission lock is released"),
        );
        daemon.shutdown().await;
    }

    // (7c) A stop while the wipe connection hangs ends within a bounded
    // time, without counting the try, and the next start goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stop_during_a_hanging_wipe_ends_at_once_and_the_try_is_not_spent() {
        let mut r = env("rot-7c").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        // The relay goes away and something that never answers takes its
        // address: the wipe's connection hangs.
        let addr = r.relay.as_ref().unwrap().running.local_addr();
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        let blackhole = tokio::net::TcpListener::bind(addr).await.unwrap();
        let _held = tokio::spawn(async move {
            let mut socks = Vec::new();
            while let Ok((s, _)) = blackhole.accept().await {
                socks.push(s);
            }
        });
        r.faults.release_point("rotation_session_closed");
        until_b("the wipe was started", || markers(&h).wipe_tries == 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let began = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(8), daemon.shutdown())
            .await
            .expect("the stop waited out the wipe");
        assert!(began.elapsed() < Duration::from_secs(8));
        let w = wire(&r.b_dir);
        let row: Value = serde_json::from_str(
            &w.meta(batonly_connector::daemon::rotation_marks::META_KEY)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            row.get("wipe_tries"),
            None,
            "the stopped try was counted: {row}"
        );
        assert_eq!(row.get("wipe_failed"), None);
        assert_eq!(row["old_session_closed"], true);
    }

    // (4) Someone holding only the old key cannot un-hold a held rotation:
    // what they can touch is the relay as the old ID (its mailbox and the
    // one connection it keeps) and envelopes they sign; B's files (the pin
    // files, the wire store, the key store) are on B's disk. An envelope
    // sealed with the old key, or with any other key, that claims to end a
    // pairing or to rotate a key is dropped, and the rotation stays held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_attacker_with_only_the_old_key_cannot_unhold_a_held_rotation() {
        let r = env("rot-attack").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        // A pin that cannot be read holds the rotation.
        let ghost = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        let ghost_file = r.b_dir.join("peers").join(format!("{ghost}.json"));
        std::fs::write(&ghost_file, b"not json").unwrap();
        h.rotation_begin().await.unwrap();
        assert_eq!(h.rotation_advance().await.unwrap(), Stage::Held);
        let b_enc = DataDir::new(&r.b_dir)
            .identity(common::test_now())
            .unwrap()
            .0
            .enc_keys
            .current_statement()
            .public_key()
            .unwrap();
        let other = DeviceKey::from_seed(&[9; 32]);
        let before = h.rotation_status().unwrap().unwrap().peers.len();
        for (name, key) in [("the old key", &r.old_key), ("another key", &other)] {
            for (seq, kind, body) in [
                (1, "pair.remove", json!({})),
                (2, "peer.unpair", json!({"peer": ghost})),
            ] {
                let env = seal_to(key, &r.b, &b_enc, seq, kind, body);
                let out = h.receive_envelope(&env);
                assert!(
                    !matches!(out, ReceiveOutcome::Accepted)
                        || h.rotation_status().unwrap().unwrap().peers.len() == before,
                    "{name} {kind}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        // Still held; the pin file is untouched; A is still paired.
        assert_eq!(h.rotation_advance().await.unwrap(), Stage::Held);
        assert_eq!(std::fs::read(&ghost_file).unwrap(), b"not json");
        assert!(DataDir::new(&r.b_dir).load_peer(&r.a).unwrap().is_some());
        assert_eq!(h.rotation_status().unwrap().unwrap().peers.len(), before);
        // Only B's own user ends the hold.
        h.rotation_exclude(&ghost).unwrap();
        until_stage(&h, "unheld by the user", Stage::NeedsSend).await;
        daemon.shutdown().await;
    }

    // The constants the spec quotes: a silent change fails here.
    #[test]
    fn the_wipe_and_wait_constants_are_the_ones_the_spec_quotes() {
        use batonly_connector::daemon::own_rotation as o;
        assert_eq!(o::WIPE_TRIES, 3);
        assert_eq!(
            o::WIPE_BACKOFF,
            [Duration::from_secs(1), Duration::from_secs(5)]
        );
        assert_eq!(o::WIPE_TRY_TIMEOUT, Duration::from_secs(60));
        assert_eq!(o::WIPE_CLOSE_TIMEOUT, Duration::from_secs(5));
        assert_eq!(o::RELAY_CONNECT_LIMIT, Duration::from_secs(30));
        assert_eq!(o::UNPAIRING_WAIT, Duration::from_secs(3));
    }

    // The test clock above does not hide the real check: a clock that is
    // at the newest key time, or really behind it (a time sync that
    // stepped it back), is refused with `rotation_clock_behind` and
    // nothing is begun; one millisecond after it begins.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_clock_at_or_behind_the_newest_key_time_is_still_refused() {
        use batonly_connector::clock::ManualClock;
        let r = env("rot-clock").await;
        let newest = DataDir::new(&r.b_dir)
            .identity(common::test_now())
            .unwrap()
            .0
            .enc_keys
            .newest_time();
        let clock = ManualClock::new(newest);
        let daemon = Daemon::start(options_on(&r, Arc::new(clock.clone()))).unwrap();
        assert!(daemon.wait_ready(T).await, "daemon reconciled");
        assert!(daemon.wait_connected(T).await, "daemon connected");
        let h = daemon.handle();
        let behind = Timestamp::from_unix_millis(newest.unix_millis() - 2_470);
        for (what, at) in [("equal", newest), ("stepped back", behind)] {
            clock.set(at);
            match h.rotation_begin().await {
                Err(batonly_connector::daemon::DaemonError::Rotation { code, .. }) => {
                    assert_eq!(code, "rotation_clock_behind", "{what}");
                }
                other => panic!("{what}: {other:?}"),
            }
            assert!(
                h.rotation_status().unwrap().is_none(),
                "{what}: nothing begun"
            );
            assert_eq!(stored_id(&r.b_dir), r.b, "{what}: the key is unchanged");
        }
        clock.set(Timestamp::from_unix_millis(newest.unix_millis() + 1));
        h.rotation_begin().await.unwrap();
        assert!(h.rotation_status().unwrap().is_some());
        daemon.shutdown().await;
    }

    // P2-1: the relay took the notice and the connector stopped before the
    // write: nothing is lost, the row is pushed again (the relay answers
    // `duplicate`) and the acceptance is recorded with the row done.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stop_after_the_relay_took_a_notice_loses_no_acceptance() {
        let r = env("rot-p21").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        r.faults.hold_point("rotation_notice_taken");
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        until_b("the relay took it, the write is held", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_notice_taken".to_owned())
        })
        .await;
        assert!(!h.rotation_status().unwrap().unwrap().peers[0].accepted);
        daemon.kill().await;
        r.faults.release_point("rotation_notice_taken");
        let again = start(&r).await;
        until_b("the acceptance is recorded after the restart", || {
            again.handle().rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        // And the row is done with it: nothing waits to be pushed.
        until_b("the outbox is empty of notices", || {
            again
                .handle()
                .wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|r| r.kind != "identity.update")
        })
        .await;
        again.shutdown().await;
    }

    // P2-2: a sign-in under way when 6c writes its mark is waited for (and
    // ended) before the wipe; the wipe never starts while it holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_wipe_waits_for_a_sign_in_that_was_under_way_at_6c() {
        let r = env("rot-p22").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        // Stop after the old mailbox was read, before the switch.
        r.faults.hold_point("rotation_drained");
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_advance().await });
        until_b("drained", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_drained".to_owned())
        })
        .await;
        // 6a is marked done only once a pass waits at the point, before
        // its read of the record: a pass that went by the point before the
        // hold and read the record after the mark would go on to the
        // switch by itself, and the point would never be reached (#1354).
        h.rotation_supersede_done_for_test().unwrap();
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_drained");
        // The restart dials as the old ID and is held between its two guard
        // checks while the switch runs.
        r.faults.hold_point("relay_connected");
        let again = start_quiet(&r).await;
        until_b("the dial is held", || {
            r.faults
                .command_log()
                .contains(&"start:relay_connected".to_owned())
        })
        .await;
        let h = again.handle();
        until_b("6c wrote its mark", || markers(&h).old_session_closed).await;
        // Longer than both 10 s waits of 6c and the wipe (P2-2b): the gate holds however
        // long the sign-in takes.
        // (Two gates, 10 s each, stand between the mark and the wipe.)
        tokio::time::sleep(Duration::from_secs(22)).await;
        assert!(
            !markers(&h).wipe_sent,
            "the wipe started with a sign-in as the old ID still under way"
        );
        assert!(!markers(&h).promoted);
        r.faults.release_point("relay_connected");
        until_b("finished", || markers(&h).promoted).await;
        assert!(markers(&h).wipe_done);
        again.shutdown().await;
    }

    // T-2 (§ 4.4): a start that finds `old_session_closed` goes on to the
    // wipe even though the pins changed meanwhile: it never reopens.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_with_the_session_closed_wipes_even_if_the_pins_changed() {
        let r = env("rot-t2").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_advance().await });
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_session_closed");
        // A device paired while the connector was down: the final check
        // would fail now.
        let a2 = DeviceIdentity::generate(common::test_now()).unwrap();
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.device_id = a2.device.device_id();
        pin.record.enc_key = a2.enc_keys.current_statement().clone();
        dd.save_peer(&pin).unwrap();
        let again = start_quiet(&r).await;
        until_b("finished without a second check", || {
            markers(&again.handle()).promoted
        })
        .await;
        assert!(markers(&again.handle()).wipe_done);
        again.shutdown().await;
    }

    // P2-3: no address at all (none recorded, no peer, no setting): the
    // wipe cannot be tried; it is not counted as three tries, the key change
    // goes on, and `old_id_not_purged` is on record.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wipe_with_no_address_fails_at_once_without_spending_tries() {
        let r = env("rot-noaddr").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        h.unpair(&r.a).await.unwrap();
        assert!(
            markers(&h).relay.is_some(),
            "the relay is recorded at begin"
        );
        // One atomic update under the record's own lock: an edit of the row
        // from here can lose to a pass that loaded it before and saves it
        // after (the recorded relay comes back, the wipe finds an address and
        // tries: seen on a loaded CI runner).
        h.rotation_forget_relay_and_supersede_for_test().unwrap();
        until_stage(&h, "promoted", Stage::Promoted).await;
        let m = markers(&h);
        assert!(m.wipe_failed && !m.wipe_done && m.promoted, "{m:?}");
        assert_eq!(m.wipe_tries, 0, "{m:?}");
        assert!(h.rotation_status().unwrap().unwrap().old_id_not_purged);
        daemon.shutdown().await;
    }

    // P2-3: a failed try is followed by the recorded wait; a stop during it
    // ends at once, and the next start honours what is left of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stop_during_the_wipe_backoff_ends_at_once_and_the_wait_is_kept() {
        use batonly_connector::clock::ManualClock;
        let mut r = env("rot-backoff").await;
        // The wait is a wall-clock time in the record. A manual clock keeps
        // the test from racing a fixed sleep against the daemon's ticks on a
        // loaded runner: no second try is due until the clock reaches the
        // recorded deadline.
        let clock = ManualClock::new(common::test_now());
        let daemon = Daemon::start(options_on(&r, Arc::new(clock.clone()))).unwrap();
        assert!(daemon.wait_ready(T).await, "daemon reconciled");
        assert!(daemon.wait_connected(T).await, "daemon connected");
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        r.faults.release_point("rotation_session_closed");
        until_b("the first try failed", || markers(&h).wipe_tries == 1).await;
        until_b("the wait is recorded", || markers(&h).wipe_retry_at > 0).await;
        let retry_at = markers(&h).wipe_retry_at;
        // No second try inside the first wait: part of it passes and the
        // clock stays before the recorded deadline.
        clock.set(Timestamp::from_unix_millis(retry_at - 400));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(markers(&h).wipe_tries, 1);
        let began = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(5), daemon.shutdown())
            .await
            .expect("a stop during the backoff ends at once");
        assert!(began.elapsed() < Duration::from_secs(5));
        let again = Daemon::start(options_on(&r, Arc::new(clock.clone()))).unwrap();
        assert!(again.wait_ready(T).await, "daemon reconciled");
        let h2 = again.handle();
        // The restart keeps what is left of the wait: no try before it, not
        // even a millisecond before the recorded deadline.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(markers(&h2).wipe_tries, 1);
        clock.set(Timestamp::from_unix_millis(retry_at - 1));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(markers(&h2).wipe_tries, 1);
        clock.set(Timestamp::from_unix_millis(retry_at));
        until_b("the second try failed", || {
            let m = markers(&h2);
            m.wipe_tries == 2 && m.wipe_retry_at > retry_at
        })
        .await;
        let second_retry_at = markers(&h2).wipe_retry_at;
        clock.set(Timestamp::from_unix_millis(second_retry_at));
        until_b("the other tries ran after the waits", || {
            markers(&h2).promoted
        })
        .await;
        let m = markers(&h2);
        assert!(m.wipe_failed && m.wipe_tries == 3, "{m:?}");
        again.shutdown().await;
    }

    // P2-4: begin waits a moment for the unpairing lock the safety task
    // takes, but not for ever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn begin_waits_a_moment_for_the_unpairing_lock_but_not_past_the_bound() {
        let r = env("rot-p24").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.hold_unpairings_for_test(Duration::from_millis(700)).await;
        h.rotation_begin()
            .await
            .expect("a lock held for an instant");
        daemon.shutdown().await;
        let r = env("rot-p24b").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.hold_unpairings_for_test(
            batonly_connector::daemon::own_rotation::UNPAIRING_WAIT + Duration::from_secs(3),
        )
        .await;
        let e = h.rotation_begin().await.unwrap_err();
        assert_eq!(e.code(), Some("rotation_unpairing_running"), "{e}");
        assert!(h.rotation_status().unwrap().is_none());
        daemon.shutdown().await;
    }

    // P2-6 and T-4: a new key change keeps what is for good (the old IDs
    // whose wipe failed, what PR 3 keeps) and resets the rest; a stop
    // between the pending key and the record leaves nothing stale.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_key_change_keeps_what_is_for_good_and_survives_a_stop_while_beginning() {
        let (r, first_new) = crash_at("rotation_final_check", "rot-p26").await;
        // The finished change's row, as a failed wipe and PR 3 would leave it.
        let w = wire(&r.b_dir);
        let key = batonly_connector::daemon::rotation_marks::META_KEY;
        let mut row: Value = serde_json::from_str(&w.meta(key).unwrap().unwrap()).unwrap();
        let old_one = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        row["not_purged"] = json!([old_one]);
        row["future_field"] = json!([{"old": "kept"}]);
        row["wipe_failed"] = json!(true);
        w.set_meta(key, &row.to_string()).unwrap();
        drop(w);
        let daemon = start(&r).await;
        let h = daemon.handle();
        // A stop between the pending key and the record.
        r.faults.hold_point("rotation_begun");
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_begin().await });
        until_b("begun, record not saved", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_begun".to_owned())
        })
        .await;
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_begun");
        let daemon = start(&r).await;
        let h = daemon.handle();
        let st = h.rotation_begin().await.unwrap();
        assert_eq!(st.old, first_new);
        assert!(!st.markers.old_session_closed && !st.markers.promoted);
        assert!(!st.markers.wipe_failed, "per-rotation: reset");
        assert!(st.markers.not_purged.contains(&old_one), "for good: kept");
        assert_eq!(st.markers.rest["future_field"][0]["old"], "kept");
        assert!(st.old_id_not_purged);
        assert!(daemon.wait_connected(Duration::from_secs(2)).await);
        daemon.shutdown().await;
    }

    // P2-1b: a notice the relay took is never marked done without its
    // acceptance: with the record unreadable at that moment the row stays
    // to be pushed again, and is done with the acceptance once it reads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_notice_is_never_marked_done_without_its_acceptance() {
        let r = env("rot-p21b").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        let w = wire(&r.b_dir);
        r.faults.hold_point("rotation_notice_taken");
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        until_b("the relay took it, the write is held", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_notice_taken".to_owned())
        })
        .await;
        // The record cannot be read when the write is made.
        let good = w.meta("own_rotation").unwrap().unwrap();
        h.rotation_set_core_row_raw_for_test("not json").unwrap();
        r.faults.release_point("rotation_notice_taken");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .any(|row| row.kind == "identity.update"),
            "the row was marked done without its acceptance"
        );
        // The record reads again: the next push records both.
        h.rotation_set_core_row_raw_for_test(&good).unwrap();
        until_b("the acceptance is recorded", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        daemon.shutdown().await;
    }

    // T-3: a peer being unpaired is left out of the pins and its accepted
    // notice holds nothing, so the unpairing check of 6b is the only thing
    // that stops the switch during an unpairing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unpairing_in_progress_stops_the_switch() {
        let r = env("rot-t3").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_drained");
        until_b("drained", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_drained".to_owned())
        })
        .await;
        // 6a is marked done only once a pass waits at the point, before
        // its read of the record: a pass that went by the point before the
        // hold and read the record after the mark would go on to the
        // switch by itself, and the point would never be reached (#1354).
        h.rotation_supersede_done_for_test().unwrap();
        // The safety task cannot finish an unpairing until the test lets it
        // (held, not for a time: a loaded machine stretches the steps below,
        // and a hold that ran out first let the unpairing finish under them).
        // The hold comes first: the task may take the record the moment it
        // is written, before a hold taken after it.
        let release = h.hold_unpairings_until_released_for_test().await;
        // The user began unpairing the accepted peer.
        assert!(h.record_unpairing(&r.a).unwrap());
        r.faults.release_point("rotation_drained");
        tokio::time::sleep(Duration::from_millis(600)).await;
        for _ in 0..3 {
            let s = h.rotation_advance().await.unwrap();
            assert_eq!(s, Stage::SwitchWaiting, "{s:?}");
        }
        let m = markers(&h);
        assert!(
            !m.final_check_passed && !m.old_session_closed && !m.wipe_sent,
            "{m:?}"
        );
        // The unpairing finishes: the rotation goes on without that peer.
        drop(release);
        h.resume_unpairings().await;
        until_stage(&h, "promoted", Stage::Promoted).await;
        daemon.shutdown().await;
    }

    // P2-3d: a wait recorded far ahead (the clock was set back) is due.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wipe_wait_far_in_the_future_is_due() {
        let mut r = env("rot-3d").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_session_closed");
        h.rotation_supersede_done_for_test().unwrap();
        until_b("the point reached", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_session_closed".to_owned())
        })
        .await;
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        r.faults.release_point("rotation_session_closed");
        until_b("the first try failed", || markers(&h).wipe_retry_at > 0).await;
        // The clock was set back an hour: the recorded time is far ahead.
        h.rotation_edit_wrapper_for_test(|w| {
            w.wipe_retry_at = common::test_now().unix_millis() + 3_600_000;
        })
        .unwrap();
        until_b("the next try ran at once", || markers(&h).wipe_tries >= 2).await;
        daemon.shutdown().await;
    }

    // P2-2c: a sign-in of the relay loop that hangs is ended by its time
    // limit, so the key change leaves `ClosingSession` in bounded time (the
    // gate of P2-2b waits for the dial; without a limit it waits for ever).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_hung_sign_in_does_not_park_the_key_change_for_ever() {
        let mut r = env("rot-p22c").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point("rotation_drained");
        let h2 = h.clone();
        let bg = tokio::spawn(async move { h2.rotation_advance().await });
        until_b("drained", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_drained".to_owned())
        })
        .await;
        // 6a is marked done only once a pass waits at the point, before
        // its read of the record: a pass that went by the point before the
        // hold and read the record after the mark would go on to the
        // switch by itself, and the point would never be reached (#1354).
        h.rotation_supersede_done_for_test().unwrap();
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_drained");
        // The relay is replaced by something that accepts and never answers.
        let addr = r.relay.as_ref().unwrap().running.local_addr();
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        let blackhole = tokio::net::TcpListener::bind(addr).await.unwrap();
        let _held = tokio::spawn(async move {
            let mut socks = Vec::new();
            while let Ok((s, _)) = blackhole.accept().await {
                socks.push(s);
            }
        });
        let again = start_quiet(&r).await;
        let h = again.handle();
        until_b("6c wrote its mark", || markers(&h).old_session_closed).await;
        // The loop's sign-in hangs; its limit ends it, the gate passes, and
        // the wipe starts (it then fails against the same address).
        let began = std::time::Instant::now();
        until_b("the key change left the gate", || markers(&h).wipe_sent).await;
        assert!(
            began.elapsed()
                < batonly_connector::daemon::own_rotation::RELAY_CONNECT_LIMIT
                    + Duration::from_secs(40),
            "{:?}",
            began.elapsed()
        );
        again.shutdown().await;
    }

    // T-5 (P2-1b): the core refuses the acceptance (a known notice whose
    // peer it does not have as queued): the row is not marked done.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_notice_the_core_refuses_to_accept_is_not_marked_done() {
        let r = env("rot-t5").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        let w = wire(&r.b_dir);
        // The record as it was before anything was queued.
        let before = w.meta("own_rotation").unwrap().unwrap();
        r.faults.hold_point("rotation_notice_taken");
        assert_eq!(h.rotation_queue_for_test().unwrap(), 1);
        until_b("the relay took it, the write is held", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_notice_taken".to_owned())
        })
        .await;
        let after = w.meta("own_rotation").unwrap().unwrap();
        h.rotation_set_core_row_raw_for_test(&before).unwrap();
        r.faults.release_point("rotation_notice_taken");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .any(|row| row.kind == "identity.update"),
            "the row was marked done although the core refused the acceptance"
        );
        h.rotation_set_core_row_raw_for_test(&after).unwrap();
        until_b("the acceptance is recorded", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        daemon.shutdown().await;
    }

    // ---------- steps 3a and 3b, and discard (#279 PR 3) ----------

    /// A's grant and a task running on B (the fake runtime blocks on it).
    async fn with_running_task(r: &Rot, h: &DaemonHandle) -> (A, String) {
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        let mut a = A::open(&r.a_dir).await;
        a.until("the grant", |q| q.grant(&r.b).unwrap().is_some())
            .await;
        let local = send(&mut a, &r.b, "A long one");
        a.until("WORKING", |q| {
            q.store()
                .task(&local)
                .unwrap()
                .is_some_and(|t| t.state == Some(TaskState::Working))
        })
        .await;
        (a, local)
    }

    fn pending_key_sent(b_dir: &Path) -> Option<bool> {
        let ks = DataDir::new(b_dir).key_store().unwrap();
        DeviceIdentity::pending_rotation(&ks)
            .unwrap()
            .map(|p| p.sent())
    }

    // S-13, S-17 (3a, 3b; mutation 25): serving stops, the running task ends
    // `provider_key_rotated`, and only then is the notice queued: A has the
    // task's last event before it applies the key change, so it records B's
    // reason, never `peer_key_rotated`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stopping_serving_ends_the_tasks_before_the_notice_is_sent() {
        let r = env("rot-3a").await;
        r.fake.script(Behaviour::Block);
        let daemon = start(&r).await;
        let h = daemon.handle();
        let (mut a, local) = with_running_task(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        // Until 3a B serves as before.
        assert!(!markers(&h).serving_stopped);
        assert!(canceled_reasons(&h).is_empty());
        assert_eq!(pending_key_sent(&r.b_dir), Some(false));

        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        let m = markers(&h);
        assert!(m.serving_stopped);
        assert_eq!(m.notices.len(), 1);
        assert_eq!(canceled_reasons(&h), ["provider_key_rotated"]);
        assert_eq!(pending_key_sent(&r.b_dir), Some(true));
        assert!(h.rotation_status().unwrap().unwrap().peers[0].queued);

        a.until("the task's end", |q| {
            q.store()
                .task(&local)
                .unwrap()
                .is_some_and(|t| t.state == Some(TaskState::Canceled))
        })
        .await;
        // The key change reached A after the task's last event.
        a.until("A applied the key change", |_q| {
            DataDir::new(&r.a_dir)
                .load_peer(&r.b)
                .ok()
                .flatten()
                .is_none()
        })
        .await;
        let view = a.req.store().task(&local).unwrap().unwrap();
        assert_eq!(view.reason.as_deref(), Some("provider_key_rotated"));
        // The relay takes the notice and the key change goes on to 6a.
        until_stage(&h, "6a is next", Stage::AwaitingSupersede).await;
        daemon.shutdown().await;
    }

    // S-21 (before 3a B still serves): nothing is stopped or sent while a
    // peer is held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_held_peer_keeps_serving_open_and_nothing_is_sent() {
        let r = env("rot-3a-held").await;
        r.fake.script(Behaviour::Block);
        let daemon = start(&r).await;
        let h = daemon.handle();
        let _a = with_running_task(&r, &h).await;
        let ghost = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        std::fs::write(
            r.b_dir.join("peers").join(format!("{ghost}.json")),
            b"not json",
        )
        .unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "held", Stage::Held).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::Held);
        let m = markers(&h);
        assert!(!m.serving_stopped && m.notices.is_empty());
        assert!(canceled_reasons(&h).is_empty(), "the task still runs");
        assert_eq!(pending_key_sent(&r.b_dir), Some(false));
        daemon.shutdown().await;
    }

    // S-13 (3a discard): a discard while 3a is settling lets it go, reopens
    // serving, removes the pending key and leaves the ended task ended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn discard_during_3a_reopens_serving_and_the_ended_task_stays_ended() {
        let r = env("rot-3a-discard").await;
        r.fake.script(Behaviour::Block);
        let daemon = start(&r).await;
        let h = daemon.handle();
        let (mut a, _local) = with_running_task(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        r.faults.hold_point("rotation_settled");
        let h2 = h.clone();
        let sending = tokio::spawn(async move { h2.rotation_send().await });
        until_b("3a settled", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_settled".to_owned())
        })
        .await;
        assert!(markers(&h).serving_stopped);
        let h3 = h.clone();
        let discarding = tokio::spawn(async move { h3.rotation_discard().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.faults.release_point("rotation_settled");
        // The step lets go without sending; the discard goes through.
        assert_eq!(sending.await.unwrap().unwrap(), Stage::NeedsSend);
        discarding.await.unwrap().unwrap();

        assert!(h.rotation_status().unwrap().is_none());
        let w = wire(&r.b_dir);
        assert!(w.meta("own_rotation").unwrap().is_none());
        assert!(
            !w.meta(batonly_connector::daemon::rotation_marks::META_KEY)
                .unwrap()
                .is_some_and(|t| t.contains("serving_stopped"))
        );
        assert_eq!(pending_key_sent(&r.b_dir), None, "the pending key is gone");
        assert_eq!(stored_id(&r.b_dir), r.b);
        assert_eq!(canceled_reasons(&h), ["provider_key_rotated"]);
        // Serving is open again: a new task is taken.
        let again = send(&mut a, &r.b, "Another");
        a.until("the new task is taken", |q| {
            q.store()
                .task(&again)
                .unwrap()
                .is_some_and(|t| t.state.is_some() && t.state != Some(TaskState::Submitted))
        })
        .await;
        let view = a.req.store().task(&again).unwrap().unwrap();
        assert_ne!(view.state, Some(TaskState::Rejected), "{view:?}");
        assert_ne!(view.reason.as_deref(), Some("provider_rotating"));
        daemon.shutdown().await;
    }

    // Discard is refused once the notices are queued: the key change only
    // goes forward, and nothing is touched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn discard_after_the_notices_are_queued_is_refused_and_changes_nothing() {
        let r = env("rot-3b-discard").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        let e = h.rotation_discard().await.unwrap_err();
        assert_eq!(e.code(), Some("rotation_sent"), "{e}");
        assert!(h.rotation_status().unwrap().is_some());
        assert!(markers(&h).serving_stopped);
        assert_eq!(pending_key_sent(&r.b_dir), Some(true));
        daemon.shutdown().await;
    }

    // S-5 (killed after the key store's sent mark, before the notices): a
    // start keeps serving stopped (3c), a discard is refused because the key
    // store says sent, and the next send queues the notice exactly once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_kill_between_the_sent_mark_and_the_notices_is_finished_once() {
        let r = env("rot-3b-crash").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        r.faults.hold_point("rotation_marked_sent");
        let h2 = h.clone();
        let bg = tokio::spawn(async move {
            let _ = h2.rotation_send().await;
        });
        until_b("the sent mark is written", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_marked_sent".to_owned())
        })
        .await;
        bg.abort();
        daemon.kill().await;
        // The old send is over before its point is opened.
        assert!(bg.await.unwrap_err().is_cancelled());
        r.faults.release_point("rotation_marked_sent");
        assert_eq!(pending_key_sent(&r.b_dir), Some(true));

        let again = start_quiet(&r).await;
        let h = again.handle();
        assert!(markers(&h).serving_stopped, "serving stays stopped");
        assert!(!h.rotation_status().unwrap().unwrap().peers[0].queued);
        let e = h.rotation_discard().await.unwrap_err();
        assert_eq!(e.code(), Some("rotation_sent"), "{e}");
        until_stage(&h, "the notice is owed", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        assert_eq!(markers(&h).notices.len(), 1);
        // A second call queues nothing more.
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        assert_eq!(markers(&h).notices.len(), 1);
        // And that one goes out. Waited for, not added up: the outbox row and
        // "accepted" are written together, so read one after the other they
        // can count one notice twice (#1298).
        until_b("the relay took the notice", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        assert!(
            !h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .any(|row| row.kind == "identity.update")
        );
        again.shutdown().await;
    }

    // The key change task stops serving and sends by itself once every peer
    // is allowlisted (nothing else calls the step in a release build).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_key_change_task_stops_serving_and_sends_by_itself() {
        let r = env("rot-3-auto").await;
        r.fake.script(Behaviour::Block);
        let daemon = start(&r).await;
        let h = daemon.handle();
        let _a = with_running_task(&r, &h).await;
        r.faults.hold_rotation_send(false);
        h.rotation_begin().await.unwrap();
        until_b("stopped and sent", || {
            let m = markers(&h);
            m.serving_stopped && m.notices.len() == 1
        })
        .await;
        assert_eq!(canceled_reasons(&h), ["provider_key_rotated"]);
        until_b("the relay took the notice", || {
            h.rotation_status().unwrap().unwrap().peers[0].accepted
        })
        .await;
        daemon.shutdown().await;
    }

    // #289-style supervision: the key change task restarts after a panic,
    // and the daemon is not ready while it is down.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dead_key_change_task_is_restarted_and_readiness_follows() {
        let r = env("rot-task").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        r.faults.hold_restarts(true);
        r.faults.panic_task("rotation", 1);
        assert!(
            daemon.wait_not_ready(T).await,
            "not ready with no key change task"
        );
        let down = h.health();
        assert_eq!(
            (down.restarts, down.down.as_slice()),
            (1, ["rotation".to_owned()].as_slice())
        );
        r.faults.hold_restarts(false);
        assert!(daemon.wait_ready(T).await);
        // The restarted task does the work: a key change under way is carried
        // to its first stop with the ticker doing nothing for it.
        h.rotation_begin().await.unwrap();
        until_b("allowlisted by the task", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.allowed)
        })
        .await;
        daemon.shutdown().await;
    }

    // S-5, S-17 (killed right after `serving_stopped` is written, before any
    // task was ended): the start ends the open task `provider_key_rotated`
    // before it reconciles, nothing is reattached, and the send then goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_kill_right_after_serving_stopped_is_written_ends_the_task_at_start() {
        let r = env("rot-3a-crash").await;
        r.fake.script(Behaviour::Block);
        r.fake.set_restart_behaviour(RestartBehaviour::Keep);
        let daemon = start(&r).await;
        let h = daemon.handle();
        let (_a, _local) = with_running_task(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        r.faults.hold_point("rotation_serving_stopped");
        let h2 = h.clone();
        let bg = tokio::spawn(async move {
            let _ = h2.rotation_send().await;
        });
        until_b("the mark is written", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_serving_stopped".to_owned())
        })
        .await;
        assert!(markers(&h).serving_stopped);
        assert!(canceled_reasons(&h).is_empty(), "no task ended yet");
        bg.abort();
        daemon.kill().await;
        r.faults.release_point("rotation_serving_stopped");
        r.fake.restart(0);

        let again = start_quiet(&r).await;
        let h = again.handle();
        let report = h.last_reconcile().unwrap();
        assert_eq!(report.paused_canceled.len(), 1, "{report:?}");
        assert!(report.reattached.is_empty(), "{report:?}");
        assert_eq!(canceled_reasons(&h), ["provider_key_rotated"]);
        assert_eq!(pending_key_sent(&r.b_dir), Some(false));
        until_stage(&h, "the notice is owed", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        assert_eq!(markers(&h).notices.len(), 1);
        again.shutdown().await;
    }

    // R2-4 (the soft wait of 3a): the final events of an ended task are
    // waited for, a limited time, before the notice is queued; with the
    // relay gone the step waits the limit out and then sends anyway.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_relay_that_takes_nothing_holds_the_notice_for_the_limit_only() {
        let mut r = env("rot-3a-wait").await;
        r.fake.script(Behaviour::Block);
        let mut o = options(&r);
        o.relay_timing.request = Duration::from_millis(500);
        let daemon = Daemon::start(o).unwrap();
        assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
        let h = daemon.handle();
        let (_a, _local) = with_running_task(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        r.relay.take().unwrap().running.shutdown().await.unwrap();
        let began = std::time::Instant::now();
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        let took = began.elapsed();
        assert!(
            took >= Duration::from_millis(900),
            "the notice went at once, not after the wait: {took:?}"
        );
        assert!(took < Duration::from_secs(30), "{took:?}");
        assert_eq!(canceled_reasons(&h), ["provider_key_rotated"]);
        assert_eq!(markers(&h).notices.len(), 1);
        daemon.shutdown().await;
    }

    // R929-3 (fail closed): a `tunnels` table that cannot be read counts as a
    // Mode 3 record open: the notice is not queued and 3a stays settling.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unreadable_mode3_record_table_keeps_3a_settling() {
        let r = env("rot-3a-tunnels").await;
        let mut o = options(&r);
        o.relay_timing.request = Duration::from_millis(300);
        let daemon = Daemon::start(o).unwrap();
        assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
        let h = daemon.handle();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        rusqlite::Connection::open(r.b_dir.join("connector").join("tasks.sqlite"))
            .unwrap()
            .execute("DROP TABLE tunnels", [])
            .unwrap();
        assert_eq!(h.rotation_send().await.unwrap(), Stage::Settling);
        assert!(markers(&h).notices.is_empty(), "no notice queued");
        assert_eq!(pending_key_sent(&r.b_dir), Some(false));
        daemon.shutdown().await;
    }

    // ---------- step 6a: supersede, the journal (#279 PR 3, second half) ----------

    /// A's grant, a key change begun and its notices accepted; step 6a is
    /// then let loose and held at `point` (inside it, or just after).
    async fn to_supersede(r: &Rot, h: &DaemonHandle, point: &str) {
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point(point);
        r.faults.hold_rotation_supersede(false);
        until_b(&format!("{point} reached"), || {
            r.faults.command_log().contains(&format!("start:{point}"))
        })
        .await;
    }

    fn stored_grants(h: &DaemonHandle) -> Vec<batonly_core::grant::Grant> {
        h.orchestrator().store().grants().unwrap()
    }

    fn revocation_records(
        h: &DaemonHandle,
        r: &Rot,
        g: &batonly_core::grant::Grant,
    ) -> Vec<(String, Option<String>)> {
        use batonly_connector::audit::{self, AuditEvent};
        h.orchestrator().release_audit_log(&g.grant_id);
        let log = audit::log_path(&r.b_dir.join("connector").join("audit"), &g.grant_id);
        audit::verify(&log, &g.grant_id, None)
            .unwrap()
            .into_iter()
            .filter_map(|x| match x.event {
                AuditEvent::Revocation {
                    reason,
                    replaced_by,
                    ..
                } => Some((reason, replaced_by)),
                _ => None,
            })
            .collect()
    }

    // 6a (plan mutations 15, 23): the grant is revoked with the OLD key
    // before anything irreversible, `provider_key_rotated` is its reason,
    // its journal row is owed with a pre-allocated ID, and the normal
    // revocation path (which tells A and drops the token) is not used.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_supersede_revokes_the_grant_with_the_old_key_and_journals_it() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-6a").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_supersede_done").await;
        let m = markers(&h);
        assert!(m.supersede_done);
        let grants = stored_grants(&h);
        assert_eq!(grants.len(), 1);
        let g = &grants[0];
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Revoked);
        assert_eq!(g.revision, 2);
        assert_eq!(g.provider, r.b);
        // Signed by the old key: it verifies against the old device ID.
        batonly_core::grant::Grant::verify(&g.to_value(), &r.b).unwrap();
        assert_eq!(m.journal.len(), 1);
        let row = &m.journal[0];
        assert_eq!(row.status, JournalStatus::Owed);
        assert_eq!(row.peer, r.a);
        assert_eq!(row.old_grant, g.grant_id.as_str());
        assert!(row.new_grant.parse::<batonly_core::types::Uuid7>().is_ok());
        assert_ne!(row.new_grant, row.old_grant);
        // Its record names the replacement, with B's own reason; nothing
        // went through the normal revocation (no pending one, no
        // `grant.revoke`).
        assert_eq!(
            revocation_records(&h, &r, g),
            [(
                "provider_key_rotated".to_owned(),
                Some(row.new_grant.clone())
            )]
        );
        assert!(
            h.orchestrator()
                .store()
                .pending_revocations()
                .unwrap()
                .is_empty()
        );
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|row| row.kind != "grant.revoke")
        );
        r.faults.release_point("rotation_supersede_done");
        daemon.shutdown().await;
    }

    // 6a (plan mutation 23, S-14): an EXPIRED grant is revoked with the old
    // key too, gets no journal row and is never re-issued.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_expired_grant_is_revoked_with_the_old_key_and_gets_no_journal_row() {
        let r = env("rot-6a-expired").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        // The grant expired a day ago (signed by the old key, as B would
        // have issued it then).
        let mut g = stored_grants(&h).remove(0);
        g.revision += 1;
        g.issued_at =
            Timestamp::from_unix_millis(common::test_now().unix_millis() - 2 * 86_400_000);
        g.expires_at = Some(Timestamp::from_unix_millis(
            common::test_now().unix_millis() - 86_400_000,
        ));
        let g = g.sign(r.old_key.signing_key()).unwrap();
        assert!(h.orchestrator().store().put_grant(&g).unwrap());
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point("rotation_supersede_done");
        r.faults.hold_rotation_supersede(false);
        until_b("6a reached its end", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_supersede_done".to_owned())
        })
        .await;
        let m = markers(&h);
        let now = stored_grants(&h).remove(0);
        assert_eq!(now.status, batonly_core::grant::GrantStatus::Revoked);
        assert!(m.journal.is_empty(), "no row for an expired grant: {m:?}");
        assert_eq!(m.superseded_expired, [g.grant_id.as_str().to_owned()]);
        assert_eq!(
            revocation_records(&h, &r, &now),
            [("provider_key_rotated".to_owned(), None)]
        );
        r.faults.release_point("rotation_supersede_done");
        daemon.shutdown().await;
    }

    // S-5 (6a part done), mutation 16: a kill after the revoked revision is
    // stored and before its record is written. The restart runs 6a again:
    // the same journal row and ID, the grant not revoked twice, the missing
    // record written once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_kill_in_the_middle_of_6a_is_finished_once_with_the_same_ids() {
        let r = env("rot-6a-crash").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_supersede_grant_revoked").await;
        let before = markers(&h).journal.clone();
        assert_eq!(before.len(), 1);
        assert!(!markers(&h).supersede_done);
        // The process dies: its open audit log goes with it.
        h.orchestrator().release_audit_log(
            &before[0]
                .old_grant
                .parse::<batonly_core::types::Uuid7>()
                .unwrap(),
        );
        daemon.kill().await;
        r.faults.release_point("rotation_supersede_grant_revoked");
        r.faults.hold_point("rotation_supersede_done");

        let again = start_quiet(&r).await;
        let h = again.handle();
        r.faults.hold_rotation_supersede(false);
        until_b("6a finished", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_supersede_done".to_owned())
        })
        .await;
        let m = markers(&h);
        assert_eq!(m.journal, before, "the same row and the same new ID");
        let g = stored_grants(&h).remove(0);
        assert_eq!(g.revision, 2, "revoked once");
        assert_eq!(
            revocation_records(&h, &r, &g),
            [(
                "provider_key_rotated".to_owned(),
                Some(before[0].new_grant.clone())
            )]
        );
        r.faults.release_point("rotation_supersede_done");
        again.shutdown().await;
    }

    // S-5 (journal written, no revision yet): a kill after the revoked revision is
    // stored and before its record is written. The restart runs 6a again:
    // the same journal row and ID, the grant not revoked twice, the missing
    // record written once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_kill_after_the_journal_and_before_any_revision_keeps_the_same_ids() {
        let r = env("rot-6a-crash2").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_supersede_journal").await;
        let before = markers(&h).journal.clone();
        assert_eq!(before.len(), 1);
        assert!(!markers(&h).supersede_done);
        // The process dies: its open audit log goes with it.
        h.orchestrator().release_audit_log(
            &before[0]
                .old_grant
                .parse::<batonly_core::types::Uuid7>()
                .unwrap(),
        );
        daemon.kill().await;
        r.faults.release_point("rotation_supersede_journal");
        r.faults.hold_point("rotation_supersede_done");

        let again = start_quiet(&r).await;
        let h = again.handle();
        r.faults.hold_rotation_supersede(false);
        until_b("6a finished", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_supersede_done".to_owned())
        })
        .await;
        let m = markers(&h);
        assert_eq!(m.journal, before, "the same row and the same new ID");
        let g = stored_grants(&h).remove(0);
        assert_eq!(g.revision, 2, "revoked once");
        assert_eq!(m.journal.len(), 1, "one row, not one per run");
        assert_eq!(
            revocation_records(&h, &r, &g),
            [(
                "provider_key_rotated".to_owned(),
                Some(before[0].new_grant.clone())
            )]
        );
        r.faults.release_point("rotation_supersede_done");
        again.shutdown().await;
    }

    // R2-7 (mutation 26): unpairing the peer after 6a drops its owed row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unpairing_a_peer_after_6a_drops_its_owed_row() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-6a-unpair").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_superseded").await;
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Owed);
        h.unpair(&r.a).await.unwrap();
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        r.faults.release_point("rotation_superseded");
        daemon.shutdown().await;
    }

    /// A second pin whose device never allowed B's old ID, with a grant.
    async fn second_peer_with_grant(r: &Rot, h: &DaemonHandle) -> DeviceId {
        let a2 = DeviceIdentity::generate(common::test_now()).unwrap();
        let a2_id = a2.device.device_id();
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.device_id = a2_id.clone();
        pin.record.enc_key = a2.enc_keys.current_statement().clone();
        dd.save_peer(&pin).unwrap();
        h.reload_peers();
        h.issue_tied(&a2_id, &auto_spec()).await.unwrap();
        a2_id
    }

    // R2-7: an excluded peer whose notice was never queued gets a dropped
    // row (nothing is re-issued to it); one that was told keeps an owed row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_excluded_peer_is_dropped_if_never_told_and_owed_if_told() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        // Never told.
        let r = env("rot-6a-excl-a").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let a2 = second_peer_with_grant(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        h.rotation_exclude(&a2).unwrap();
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("A's notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .filter(|p| p.peer == r.a)
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point("rotation_supersede_done");
        r.faults.hold_rotation_supersede(false);
        until_b("6a done", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_supersede_done".to_owned())
        })
        .await;
        let rows = markers(&h).journal;
        let of = |id: &DeviceId| rows.iter().find(|x| &x.peer == id).unwrap().status;
        assert_eq!(of(&a2), JournalStatus::Dropped);
        r.faults.release_point("rotation_supersede_done");
        daemon.shutdown().await;

        // Told (its notice queued and refused), then excluded.
        let r = env("rot-6a-excl-b").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        let a2 = second_peer_with_grant(&r, &h).await;
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_queue_for_test().unwrap(), 2);
        h.rotation_exclude(&a2).unwrap();
        until_b("A's notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .filter(|p| p.peer == r.a)
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point("rotation_supersede_done");
        r.faults.hold_rotation_supersede(false);
        until_b("6a done", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_supersede_done".to_owned())
        })
        .await;
        let rows = markers(&h).journal;
        let of = |id: &DeviceId| rows.iter().find(|x| &x.peer == id).unwrap().status;
        assert_eq!(of(&a2), JournalStatus::Owed);
        r.faults.release_point("rotation_supersede_done");
        daemon.shutdown().await;
    }

    // ---------- the wipe task, and a restart of the relay loop (#279 PR 3) ----------

    /// R2-1 (plan mutation 19): the relay loop is restarted (a panic at the
    /// top of its dial loop, supervised) while the key change stands at
    /// `point`, after 6c wrote `old_session_closed`: it never signs in as the
    /// old ID again, and the wipe and the promotion still finish.
    async fn relay_restart_at(point: &str, name: &str) {
        let r = env(name).await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        r.faults.hold_point(point);
        h.rotation_supersede_done_for_test().unwrap();
        until_b(&format!("{point} reached"), || {
            r.faults.command_log().contains(&format!("start:{point}"))
        })
        .await;
        assert!(markers(&h).old_session_closed || point == "rotation_session_closed");
        let restarts = h.health().restarts;
        r.faults.panic_task("relay_dial", 1);
        // The session is closed at the point after this one: let it go,
        // the restart follows (the loop comes round to its top).
        if point == "rotation_session_closed" {
            r.faults.release_point(point);
        }
        until_b("the relay loop was restarted", || {
            h.health().restarts > restarts
        })
        .await;
        // The restarted loop does not sign in as the old ID.
        assert!(
            !daemon.wait_connected(Duration::from_millis(1500)).await,
            "{point}: the relay loop signed in again after its restart"
        );
        r.faults.release_point(point);
        until_b("promoted", || markers(&h).promoted).await;
        let m = markers(&h);
        assert!(m.wipe_done && m.old_session_closed, "{point}: {m:?}");
        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_relay_loop_restart_when_the_session_is_closed_does_not_sign_in_as_the_old_id() {
        relay_restart_at("rotation_session_closed", "rot-rr-closed").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_relay_loop_restart_after_the_wipe_was_sent_does_not_sign_in_as_the_old_id() {
        relay_restart_at("rotation_wipe_sent", "rot-rr-sent").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_relay_loop_restart_after_the_wipe_was_recorded_does_not_sign_in_as_the_old_id() {
        relay_restart_at("rotation_wipe_recorded", "rot-rr-recorded").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_relay_loop_restart_after_the_promotion_does_not_sign_in_as_the_old_id() {
        relay_restart_at("rotation_key_store_promoted", "rot-rr-promoted").await;
    }

    // The wipe is not run by the task that carries the steps before the
    // switch: with the wipe task dead (it panics at its top, held down) the
    // key change stops at the wipe, and the old ID stays registered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_wipe_runs_on_its_own_task_and_nothing_else_wipes() {
        let r = env("rot-wipe-task").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        begin_and_send(&h).await;
        h.rotation_supersede_done_for_test().unwrap();
        r.faults.hold_restarts(true);
        r.faults.panic_task("rotation_wipe", 1);
        assert!(daemon.wait_not_ready(T).await, "the wipe task is down");
        assert_eq!(h.health().down, ["rotation_wipe".to_owned()]);
        // Everything before the wipe still runs; the advance says so and
        // does not wipe.
        for _ in 0..8 {
            let _ = h.rotation_advance().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let m = markers(&h);
        assert!(
            m.old_session_closed && !m.wipe_sent && !m.wipe_done,
            "{m:?}"
        );
        assert!(a_allowlist(&r).await.contains(&r.b.to_string()));
        r.faults.hold_restarts(false);
        until_b("promoted", || markers(&h).promoted).await;
        assert!(markers(&h).wipe_done);
        daemon.shutdown().await;
    }

    // ---------- step 8: the start under the new key (#279 PR 3) ----------

    /// A's grant, a full key change to the promotion, and the connector shut
    /// down as the service manager does; returns the new ID and the grant.
    async fn rotate_fully(r: &Rot) -> (DeviceId, batonly_core::grant::Grant) {
        let daemon = start(r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        let old_grant = stored_grants(&h).remove(0);
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("promoted", || markers(&h).promoted).await;
        let new = h.rotation_status().unwrap().unwrap().new;
        h.orchestrator().release_audit_log(&old_grant.grant_id);
        daemon.shutdown().await;
        (new, old_grant)
    }

    // Step 8 (S-2, S-11, S-18, mutations 5, 10, 16): the first start under
    // the new key re-issues the grant by its pre-allocated ID, signed by the
    // new key with the old policy, drops what the old key sealed, restarts
    // the sequence numbers, and reopens serving.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[allow(clippy::many_single_char_names)]
    async fn the_start_under_the_new_key_reissues_the_grant_and_reopens_serving() {
        use batonly_connector::audit::{self, AuditEvent};
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-step8").await;
        let (new, old_grant) = rotate_fully(&r).await;
        let before = wire(&r.b_dir);
        let row_before = serde_json::from_str::<batonly_connector::daemon::own_rotation::Wrapper>(
            &before
                .meta(batonly_connector::daemon::rotation_marks::META_KEY)
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .journal[0]
            .clone();
        // What the old key sealed and had not been acted on: a queued
        // envelope and an inbox payload.
        {
            let c =
                rusqlite::Connection::open(r.b_dir.join("connector").join("wire.sqlite")).unwrap();
            c.execute(
                "INSERT INTO outbox (envelope_id, peer, seq, kind, envelope, created_ms) VALUES ('planted-old', ?1, 99, 'a2a.event', '{}', 1)",
                [r.a.as_str()],
            )
            .unwrap();
            c.execute(
                "UPDATE seq_out SET last_seq = 99 WHERE peer = ?1",
                [r.a.as_str()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO inbox (envelope_id, peer, seq, kind, payload, received_ms) VALUES ('planted-in', ?1, 5, 'task.request', '{}', 1)",
                [r.a.as_str()],
            )
            .unwrap();
        }
        drop(before);
        batonly_connector::store::TaskStore::open(&r.b_dir.join("connector").join("tasks.sqlite"))
            .unwrap()
            .enqueue(
                common::test_now(),
                &[batonly_connector::outbox::OutboxMessage {
                    id: "planted-orch".to_owned(),
                    recipient: r.a.clone(),
                    reply_to: None,
                    payload: batonly_connector::outbox::Outbound::GrantIssue {
                        grant: old_grant.clone(),
                    },
                }],
            )
            .unwrap();
        // A conversation of A's under the old grant.
        batonly_connector::store::TaskStore::open(&r.b_dir.join("connector").join("tasks.sqlite"))
            .unwrap()
            .runtime_context(&old_grant.grant_id, "ctx-1", || "rt-ctx-1".to_owned())
            .unwrap();

        // The inbox does not act on payloads in this run, so a payload that
        // was not dropped would stay pending.
        let mut o = options(&r);
        o.act_on_inbox = false;
        let daemon = Daemon::start(o).unwrap();
        assert!(daemon.wait_ready(T).await);
        let h = daemon.handle();
        assert_eq!(h.device_id(), new);
        until_b("the grant is re-issued", || {
            markers(&h)
                .journal
                .first()
                .is_some_and(|x| x.status == JournalStatus::Issued)
        })
        .await;
        // By its pre-allocated ID, under the new key, with the old policy.
        let g = h
            .orchestrator()
            .store()
            .grant(&row_before.new_grant.parse().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(g.provider, new);
        assert_eq!(g.revision, 1);
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Active);
        assert_eq!(g.requester, r.a);
        assert_eq!((&g.agents, &g.caps), (&old_grant.agents, &old_grant.caps));
        batonly_core::grant::Grant::verify(&g.to_value(), &new).unwrap();
        // The old grant stays revoked.
        let old_now = h
            .orchestrator()
            .store()
            .grant(&old_grant.grant_id)
            .unwrap()
            .unwrap();
        assert_eq!(old_now.status, batonly_core::grant::GrantStatus::Revoked);
        // Its record names what it replaces.
        h.orchestrator().release_audit_log(&g.grant_id);
        let log = audit::log_path(&r.b_dir.join("connector").join("audit"), &g.grant_id);
        let issued: Vec<_> = audit::verify(&log, &g.grant_id, None)
            .unwrap()
            .into_iter()
            .filter_map(|x| match x.event {
                AuditEvent::GrantIssued {
                    replaces,
                    rotated_from,
                    ..
                } => Some((replaces, rotated_from)),
                _ => None,
            })
            .collect();
        assert_eq!(
            issued,
            [(
                Some(old_grant.grant_id.as_str().to_owned()),
                Some(r.b.to_string())
            )]
        );
        // What the old key sealed is gone: counted when it was dropped.
        let d = markers(&h).step8_dropped.unwrap();
        assert!(
            d.outbox >= 1 && d.orchestrator == 1 && d.inbox >= 1,
            "{d:?}"
        );
        // The sequence starts at 1.
        let rows = h.wire().pending_outbox().unwrap();
        assert!(rows.iter().all(|x| x.envelope_id != "planted-old"));
        assert!(
            rows.iter()
                .filter(|x| x.peer == r.a.as_str())
                .map(|x| x.seq)
                .min()
                == Some(1)
                || rows.iter().all(|x| x.peer != r.a.as_str()),
            "{:?}",
            rows.iter()
                .map(|x| (x.kind.clone(), x.seq))
                .collect::<Vec<_>>()
        );
        assert!(
            h.wire()
                .pending_inbox()
                .unwrap()
                .iter()
                .all(|x| x.envelope_id != "planted-in")
        );
        // The conversation carries on under the new grant (S-2).
        assert_eq!(
            h.orchestrator()
                .store()
                .runtime_context(&g.grant_id, "ctx-1", || "minted-afresh".to_owned())
                .unwrap(),
            "rt-ctx-1"
        );
        // Serving is open again, and the record is kept. The reopen writes
        // the mark and then clears the flag, both under the admission lock:
        // once the mark is seen, the lock is taken, so the flag is read
        // after the reopen, not between its two steps (#1219).
        until_b("serving reopened", || !markers(&h).serving_stopped).await;
        drop(h.orchestrator().admission_lock().await);
        assert!(!h.orchestrator().rotation_stopped());
        let rec = markers(&h).device_record.unwrap();
        assert_eq!((rec.old, rec.new.clone()), (r.b.clone(), new));
        assert_eq!(rec.wipe, "done");
        assert_eq!(rec.grants.len(), 1);
        assert_eq!(rec.grants[0].outcome, "issued");
        daemon.shutdown().await;
    }

    /// Store `g` in B's grant store while B is down.
    fn plant_grant(r: &Rot, g: &batonly_core::grant::Grant) {
        let store = batonly_connector::store::TaskStore::open(
            &r.b_dir.join("connector").join("tasks.sqlite"),
        )
        .unwrap();
        assert!(store.put_grant(g).unwrap());
    }

    fn journal_of(
        h: &DaemonHandle,
    ) -> Vec<batonly_connector::daemon::own_rotation_grants::JournalRow> {
        markers(h).journal
    }

    // L2 (S-14): a grant that expired while its row was owed is dropped,
    // never re-issued (mutation 6).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_grant_that_expired_while_owed_is_dropped_not_reissued() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-step8-expired").await;
        let (_new, old) = rotate_fully(&r).await;
        let mut g = old.clone();
        g.revision = 3;
        g.status = batonly_core::grant::GrantStatus::Revoked;
        g.issued_at =
            Timestamp::from_unix_millis(common::test_now().unix_millis() - 2 * 86_400_000);
        g.expires_at = Some(Timestamp::from_unix_millis(
            common::test_now().unix_millis() - 86_400_000,
        ));
        plant_grant(&r, &g.sign(r.old_key.signing_key()).unwrap());
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        let new_id = journal_of(&h)[0].new_grant.clone();
        until_b("the row is settled", || {
            journal_of(&h)[0].status != JournalStatus::Owed
        })
        .await;
        assert_eq!(journal_of(&h)[0].status, JournalStatus::Dropped);
        assert!(
            h.orchestrator()
                .store()
                .grant(&new_id.parse().unwrap())
                .unwrap()
                .is_none()
        );
        daemon.shutdown().await;
    }

    // Mutation 17 (S-14): admission stays closed while a grant that is not
    // revoked names another provider, even with nothing else open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_grant_under_another_provider_keeps_serving_stopped() {
        let r = env("rot-step8-guard").await;
        let (_new, old) = rotate_fully(&r).await;
        let other = DeviceKey::generate().unwrap();
        let mut g = old.clone();
        g.grant_id = batonly_connector::ids::new_id().parse().unwrap();
        g.revision = 1;
        g.status = batonly_core::grant::GrantStatus::Active;
        g.provider = other.device_id();
        plant_grant(&r, &g.sign(other.signing_key()).unwrap());
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the grant is re-issued", || {
            journal_of(&h)[0].status
                == batonly_connector::daemon::own_rotation_grants::JournalStatus::Issued
        })
        .await;
        until_b("serving is stopped", || {
            markers(&h).serving_stopped && h.orchestrator().rotation_stopped()
        })
        .await;
        daemon.shutdown().await;
    }

    // S-19, mutation 21: a re-issue that is refused (here the one-requester
    // rule: another requester holds the agent) leaves the row owed with its
    // reason, widens nothing, and does not keep serving closed (E1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_reissue_stays_owed_and_serving_reopens() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-step8-refused").await;
        let (new, old) = rotate_fully(&r).await;
        let me = DataDir::new(&r.b_dir)
            .identity(common::test_now())
            .unwrap()
            .0;
        assert_eq!(me.device.device_id(), new);
        let a2 = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        let mut g = old.clone();
        g.grant_id = batonly_connector::ids::new_id().parse().unwrap();
        g.revision = 1;
        g.status = batonly_core::grant::GrantStatus::Active;
        g.provider = new.clone();
        g.requester = a2;
        plant_grant(&r, &g.sign(me.device.signing_key()).unwrap());
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("serving reopened", || !markers(&h).serving_stopped).await;
        let row = journal_of(&h)[0].clone();
        assert_eq!(row.status, JournalStatus::Owed);
        assert!(
            row.error
                .as_deref()
                .is_some_and(|e| e.contains("not granted")),
            "{row:?}"
        );
        assert!(
            h.orchestrator()
                .store()
                .grant(&row.new_grant.parse().unwrap())
                .unwrap()
                .is_none(),
            "nothing was widened to make it pass"
        );
        daemon.shutdown().await;
    }

    // ---------- grant commands during a key change (#279 PR 3) ----------

    /// Restart B on its new key after a full key change and wait until its
    /// grant is re-issued or settled.
    async fn restart_on_new_key(r: &Rot) -> Daemon {
        let daemon = start_quiet(r).await;
        let h = daemon.handle();
        until_b("serving reopened", || !markers(&h).serving_stopped).await;
        daemon
    }

    // Step 4 "grant rule" (mutation 9): from step 3a on, `grant issue` and
    // any change of a grant (a narrowing, a renewal) are refused with
    // `rotation_under_way`, by the handle and by the command queue; before
    // 3a they are not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn grant_issue_and_changes_are_refused_once_serving_is_stopped() {
        let r = env("rot-under-way").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        // Before 3a B serves as before: a change goes through.
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        let narrowed = GrantSpec {
            wall_clock_s: Some(60),
            ..auto_spec()
        };
        let renewed = GrantSpec {
            expires_in_days: Some(30),
            ..auto_spec()
        };
        for (what, spec) in [
            ("issue", auto_spec()),
            ("narrow", narrowed),
            ("renew", renewed),
        ] {
            let e = h.issue_tied(&r.a, &spec).await.unwrap_err();
            assert_eq!(e.code(), Some("rotation_under_way"), "{what}: {e}");
        }
        // The command the CLI queues is refused with the same code.
        let n = queue_command(&h, &issue_body(&r.b_dir, &r.a));
        let v = result_of(&h, n).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["code"], "rotation_under_way", "{v}");
        // Nothing changed: still revision 2 of the one grant, active.
        let g = stored_grants(&h).remove(0);
        assert_eq!(
            (g.revision, g.status),
            (2, batonly_core::grant::GrantStatus::Active)
        );
        daemon.shutdown().await;
    }

    // And once step 8 has reopened serving, a change is allowed again (S-7c
    // below also changes the new grant).

    // S-7a: a revoke before 6a is the normal revoke (its reason, its record);
    // 6a then finds it revoked, makes no row, and nothing is re-issued.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_before_6a_is_the_normal_one_and_nothing_is_reissued() {
        let r = env("rot-s7a").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        let revoked = h.revoke_grant(&r.a, "operator").await.unwrap();
        assert_eq!(revoked.status, batonly_core::grant::GrantStatus::Revoked);
        assert_eq!(audited_revocations(&h, &r.b_dir, &revoked), ["operator"]);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("promoted", || markers(&h).promoted).await;
        assert!(markers(&h).journal.is_empty());
        daemon.shutdown().await;
        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        assert_eq!(
            stored_grants(&h).len(),
            1,
            "nothing was issued under the new key"
        );
        again.shutdown().await;
    }

    // S-7b (mutation 26): a revoke between 6a and the re-issue only drops
    // the row; nothing is signed with the new key for it, and the grant is
    // never re-issued.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_between_6a_and_the_reissue_drops_the_row_and_signs_nothing() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-s7b").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_superseded").await;
        let row = markers(&h).journal[0].clone();
        assert_eq!(row.status, JournalStatus::Owed);
        let g = h.revoke_grant(&r.a, "operator").await.unwrap();
        assert_eq!(g.grant_id.as_str(), row.old_grant);
        assert_eq!(g.revision, 2, "no further revision was signed");
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        r.faults.release_point("rotation_superseded");
        until_b("promoted", || markers(&h).promoted).await;
        daemon.shutdown().await;
        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        assert!(
            h.orchestrator()
                .store()
                .grant(&row.new_grant.parse().unwrap())
                .unwrap()
                .is_none()
        );
        assert_eq!(stored_grants(&h).len(), 1);
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        again.shutdown().await;
    }

    // S-7c: after the re-issue a change and a revoke are the normal ones, of
    // the new grant, signed by the new key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_after_the_reissue_is_the_normal_revoke_of_the_new_grant() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-s7c").await;
        let (new, _old) = rotate_fully(&r).await;
        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        until_b("re-issued", || {
            markers(&h).journal[0].status == JournalStatus::Issued
        })
        .await;
        let new_grant = markers(&h).journal[0].new_grant.clone();
        // Serving is open and the row settled: a change is allowed again.
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        let g = h.revoke_grant(&r.a, "operator").await.unwrap();
        assert_eq!(g.grant_id.as_str(), new_grant);
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Revoked);
        assert_eq!(g.revision, 3);
        batonly_core::grant::Grant::verify(&g.to_value(), &new).unwrap();
        assert_eq!(audited_revocations(&h, &r.b_dir, &g), ["operator"]);
        again.shutdown().await;
    }

    // R2-7 third bullet (plan mutation 26, S-30): a revoke committed before
    // the key change whose job never ran (held at the commit) is finished
    // locally at the first start under the new key: its record is written,
    // its pending mark is cleared, and the revision the old key signed is
    // never sent under the new ID.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revocation_pending_at_promotion_is_finished_locally_and_never_sent() {
        let r = env("rot-r27-pending").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        // The revoke commits and its job is held: pending, never started.
        r.faults.hold_point("revoke_committed");
        let h2 = h.clone();
        let a = r.a.clone();
        let revoking = tokio::spawn(async move { h2.revoke_grant(&a, "operator").await });
        until_b("the revoke committed", || {
            r.faults
                .command_log()
                .contains(&"start:revoke_committed".to_owned())
        })
        .await;
        assert_eq!(
            h.orchestrator()
                .store()
                .pending_revocations()
                .unwrap()
                .len(),
            1
        );
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("promoted", || markers(&h).promoted).await;
        let g = stored_grants(&h).remove(0);
        h.orchestrator().release_audit_log(&g.grant_id);
        // The process dies with the job never started. The ticks are parked
        // first: dropping the held revoke frees its claim, which a running
        // tick would use to finish the revocation. No handle is left for
        // `kill` to wait for.
        r.faults.hold_ticker(true);
        r.faults.hold_safety(true);
        until_b("the ticks are parked", || {
            r.faults.ticker_parked() && r.faults.safety_parked()
        })
        .await;
        revoking.abort();
        let _ = revoking.await;
        r.faults.release_point("revoke_committed");
        drop(h);
        daemon.kill().await;
        assert!(
            !wire(&r.b_dir)
                .sent_kinds(&r.a)
                .unwrap()
                .contains(&"grant.revoke".to_owned())
        );

        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        // Give the ticks the chance to send it, as they would a pending one.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            h.orchestrator()
                .store()
                .pending_revocations()
                .unwrap()
                .is_empty()
        );
        assert!(
            !h.wire()
                .sent_kinds(&r.a)
                .unwrap()
                .contains(&"grant.revoke".to_owned()),
            "the old key's revision was sent under the new ID: {:?}",
            h.wire().sent_kinds(&r.a).unwrap()
        );
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|x| x.kind != "grant.revoke")
        );
        assert_eq!(audited_revocations(&h, &r.b_dir, &g), ["operator"]);
        again.shutdown().await;
    }

    // S-20 (#279): the note that a grant or card must be sent again (its
    // `grant.issue` ran out while the peer was away) is kept in the wire
    // store, and step 8's drops leave it: a peer that is not loaded keeps its
    // note across the restart under the new key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_note_to_send_state_again_survives_the_restart_and_step_8() {
        let r = env("rot-s20").await;
        let (_new, _old) = rotate_fully(&r).await;
        let ghost = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        let key = format!("resend/{ghost}");
        let note = r#"{"kinds":["grant.issue","card.update"],"reason":"x"}"#;
        wire(&r.b_dir).set_meta(&key, note).unwrap();
        let again = start_quiet(&r).await;
        let h = again.handle();
        until_b("step 8 ran", || markers(&h).step8_cleaned).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(h.wire().meta(&key).unwrap().as_deref(), Some(note));
        again.shutdown().await;
    }

    /// Whether the core row says `peer` applied the key change.
    fn core_applied(h: &DaemonHandle, peer: &DeviceId) -> bool {
        let t = h.wire().meta("own_rotation").unwrap().unwrap();
        let v: Value = serde_json::from_str(&t).unwrap();
        v["peers"][peer.to_string()]["applied"] == true
    }

    // PR 4b (#279, 3 step 9): a requester that has not applied the key change
    // is not shown applied, and the doctor says so only after 7 days; once
    // it applies, the relay takes a push from the new ID to it and the
    // device-level record says `applied`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_requester_shows_applied_when_the_relay_takes_a_push_from_the_new_id() {
        let r = env("rot-4b-applied").await;
        let (_new, _old) = rotate_fully(&r).await;
        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        until_b("step 8 ran", || markers(&h).step8_cleaned).await;
        // A has not applied the change: the relay refuses the new ID.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!core_applied(&h, &r.a));
        let m = markers(&h);
        let rec = m.device_record.as_ref().expect("a record");
        assert!(!format!("{rec:?}").contains("applied"), "{rec:?}");
        // The doctor reads it without the daemon's help and says nothing
        // alarming within the 7 days.
        let now = common::test_now().unix_millis();
        let checks = batonly_connector::daemon::own_rotation_doctor::checks(&r.b_dir, now);
        assert!(
            checks.iter().all(|c| !c.detail.contains("has not applied")),
            "{checks:?}"
        );
        let late = now + batonly_connector::daemon::own_rotation_probe::NOTICE_AFTER_MS + 1;
        let checks = batonly_connector::daemon::own_rotation_doctor::checks(&r.b_dir, late);
        assert!(
            checks.iter().any(|c| c.detail.contains("has not applied")),
            "{checks:?}"
        );
        // A applies it: the relay takes the next push from the new ID.
        let mut a = A::open(&r.a_dir).await;
        a.until("A applied the key change", |_q| {
            DataDir::new(&r.a_dir)
                .load_peer(&r.b)
                .ok()
                .flatten()
                .is_none()
        })
        .await;
        until_b("the requester shows applied", || core_applied(&h, &r.a)).await;
        until_b("the record says applied", || {
            markers(&h)
                .device_record
                .is_some_and(|d| format!("{d:?}").contains("applied"))
        })
        .await;
        again.shutdown().await;
    }

    // ---------- review fixes SF-2, SF-3, SF-4, N5 (#279 PR 3) ----------

    fn tasks_store(r: &Rot) -> batonly_connector::store::TaskStore {
        batonly_connector::store::TaskStore::open(&r.b_dir.join("connector").join("tasks.sqlite"))
            .unwrap()
    }

    // SF-2: a kill between the publish of the re-issued grant and the carry
    // of A's contexts: the restart sees the grant stored and still carries
    // the contexts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_kill_between_the_reissue_and_the_context_carry_is_finished_on_restart() {
        let r = env("rot-sf2").await;
        let (_new, old) = rotate_fully(&r).await;
        tasks_store(&r)
            .runtime_context(&old.grant_id, "ctx-1", || "rt-ctx-1".to_owned())
            .unwrap();
        r.faults.hold_point("rotation_reissue_published");
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the grant is published", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_reissue_published".to_owned())
        })
        .await;
        let new_grant = markers(&h).journal[0].new_grant.parse().unwrap();
        assert!(
            h.orchestrator()
                .store()
                .context_mapping(&new_grant, "ctx-1")
                .unwrap()
                .is_none(),
            "not carried yet"
        );
        h.orchestrator().release_audit_log(&new_grant);
        daemon.kill().await;
        r.faults.release_point("rotation_reissue_published");
        let again = start_quiet(&r).await;
        let h = again.handle();
        until_b("settled", || {
            markers(&h).journal[0].status
                == batonly_connector::daemon::own_rotation_grants::JournalStatus::Issued
        })
        .await;
        assert_eq!(
            h.orchestrator()
                .store()
                .runtime_context(&new_grant, "ctx-1", || "minted-afresh".to_owned())
                .unwrap(),
            "rt-ctx-1"
        );
        again.shutdown().await;
    }

    /// A full key change with A's grant expired, then B restarted; the
    /// record of it. `forget_requester`: the wrapper as an earlier build
    /// wrote it, without the requester of the expired grant.
    async fn record_of_an_expired_grant(name: &str, forget_requester: bool) {
        let r = env(name).await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        let mut g = stored_grants(&h).remove(0);
        g.revision += 1;
        g.issued_at =
            Timestamp::from_unix_millis(common::test_now().unix_millis() - 2 * 86_400_000);
        g.expires_at = Some(Timestamp::from_unix_millis(
            common::test_now().unix_millis() - 86_400_000,
        ));
        let g = g.sign(r.old_key.signing_key()).unwrap();
        assert!(h.orchestrator().store().put_grant(&g).unwrap());
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("promoted", || markers(&h).promoted).await;
        h.orchestrator().release_audit_log(&g.grant_id);
        daemon.shutdown().await;
        if forget_requester {
            let w = wire(&r.b_dir);
            let key = batonly_connector::daemon::rotation_marks::META_KEY;
            let mut row: Value = serde_json::from_str(&w.meta(key).unwrap().unwrap()).unwrap();
            assert!(
                row.as_object_mut()
                    .unwrap()
                    .remove("superseded_expired_by")
                    .is_some()
            );
            w.set_meta(key, &row.to_string()).unwrap();
        }
        let again = start_quiet(&r).await;
        let h = again.handle();
        until_b("the record is written", || {
            markers(&h).device_record.is_some()
        })
        .await;
        let rec = markers(&h).device_record.unwrap();
        let expired: Vec<_> = rec
            .grants
            .iter()
            .filter(|x| x.outcome == "expired")
            .collect();
        assert_eq!(expired.len(), 1, "{rec:?}");
        assert_eq!(expired[0].peer, r.a, "the requester, not B's own old ID");
        again.shutdown().await;
    }

    // SF-3: the record names the requester of an expired grant.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_record_names_the_requester_of_an_expired_grant() {
        record_of_an_expired_grant("rot-sf3", false).await;
    }

    // SF-3: and for a row an earlier build wrote (no requester kept), from
    // the stored grant.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_record_reads_the_requester_from_the_grant_for_an_older_row() {
        record_of_an_expired_grant("rot-sf3b", true).await;
    }

    // SF-4: a `pair remove` that finishes between the re-issue's check and
    // its `grant_ops` hold gets no grant, no `grant.issue` and no copy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unpairing_between_the_reissue_check_and_the_store_gets_no_grant() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-sf4").await;
        let _ = rotate_fully(&r).await;
        r.faults.hold_point("rotation_reissue_checked");
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the re-issue checked the peer", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_reissue_checked".to_owned())
        })
        .await;
        let new_grant = markers(&h).journal[0].new_grant.clone();
        h.unpair(&r.a).await.unwrap();
        r.faults.release_point("rotation_reissue_checked");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            h.orchestrator()
                .store()
                .grant(&new_grant.parse().unwrap())
                .unwrap()
                .is_none(),
            "a grant was stored for an unpaired peer"
        );
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|x| x.kind != "grant.issue")
        );
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        again_shutdown(daemon).await;
    }

    async fn again_shutdown(d: Daemon) {
        d.shutdown().await;
    }

    // N5: the record names THIS key change's wipe; an ID an earlier key
    // change left unpurged does not make it "old_id_not_purged" (that is the
    // status's, kept for good).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_record_names_this_key_changes_wipe_not_an_earlier_ones() {
        let r = env("rot-n5").await;
        // Start and stop once, so the stores exist.
        start(&r).await.shutdown().await;
        let ghost = DeviceIdentity::generate(common::test_now())
            .unwrap()
            .device
            .device_id();
        wire(&r.b_dir)
            .set_meta(
                batonly_connector::daemon::rotation_marks::META_KEY,
                &json!({ "not_purged": [ghost] }).to_string(),
            )
            .unwrap();
        let (_new, _old) = rotate_fully(&r).await;
        let again = start_quiet(&r).await;
        let h = again.handle();
        until_b("the record is written", || {
            markers(&h).device_record.is_some()
        })
        .await;
        assert_eq!(markers(&h).device_record.unwrap().wipe, "done");
        assert!(h.rotation_status().unwrap().unwrap().old_id_not_purged);
        again.shutdown().await;
    }

    // Q2 (#279): a lost-state resend never sends a revoked revision the old
    // device key signed under the new ID (mutation: the provider check).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_resend_does_not_send_an_old_key_revoked_grant_under_the_new_id() {
        let r = env("rot-q2").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        to_supersede(&r, &h, "rotation_superseded").await;
        // Revoked between 6a and the re-issue: the peer's current grant is
        // the revoked revision the old key signed.
        h.revoke_grant(&r.a, "operator").await.unwrap();
        r.faults.release_point("rotation_superseded");
        until_b("promoted", || markers(&h).promoted).await;
        let new_id = h.rotation_status().unwrap().unwrap().new;
        daemon.shutdown().await;
        let key = format!("resend/{}", r.a);
        wire(&r.b_dir)
            .set_meta(&key, r#"{"kinds":["grant.revoke"],"reason":"operator"}"#)
            .unwrap();
        // #1880: A allows B's new ID at the relay before B starts again. A
        // has applied nothing here, so without this the first thing the
        // restarted B sends to A is refused (`relay.not_allowed`), A goes on
        // the per-recipient backoff (up to 5 minutes), and the tick skips A
        // while it refuses: the note is then not acted on within the
        // test's time. The assertion below is unchanged: nothing the old key
        // signed is sent to A, with the relay taking everything.
        {
            let mut a = A::open(&r.a_dir).await;
            a.client.peers_allow(&new_id).await.unwrap();
        }
        let again = start_quiet(&r).await;
        let h = again.handle();
        let deadline = tokio::time::Instant::now() + T;
        while h.wire().meta(&key).unwrap().is_some() {
            if tokio::time::Instant::now() >= deadline {
                // Which peer it waited for, B's key change as it stands, and
                // whether the relay would take B's new ID to A at all (it
                // refuses B's sends to A when A does not allow it).
                let allowed = a_allowlist(&r).await;
                panic!(
                    "timed out after {T:?} waiting for the resend note for peer {} (A) to be acted on; \
                     rotation status: {:?}; B's new ID {new_id} is allowed by A at the relay: {} \
                     (A's allowlist: {allowed:?}); sent to A: {:?}",
                    r.a,
                    h.rotation_status(),
                    allowed.contains(&new_id.to_string()),
                    h.wire().sent_kinds(&r.a),
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !h.wire()
                .sent_kinds(&r.a)
                .unwrap()
                .contains(&"grant.revoke".to_owned()),
            "{:?}",
            h.wire().sent_kinds(&r.a).unwrap()
        );
        again.shutdown().await;
    }

    // Q3: the connector's own revocation reasons are not an operator's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_operator_cannot_revoke_with_a_reason_the_connector_keeps_for_itself() {
        let r = env("rot-q3").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        for reason in ["provider_key_rotated", "peer_unpaired", "Peer_Key_Rotated "] {
            let e = h.revoke_grant(&r.a, reason).await.unwrap_err();
            assert_eq!(e.code(), Some("revoke_reason_reserved"), "{reason}: {e}");
            let n = queue_command(
                &h,
                &json!({"op": "grant.revoke", "peer": r.a, "reason": reason}),
            );
            let v = result_of(&h, n).await;
            assert_eq!(v["code"], "revoke_reason_reserved", "{v}");
        }
        assert_eq!(
            stored_grants(&h).remove(0).status,
            batonly_core::grant::GrantStatus::Active
        );
        h.revoke_grant(&r.a, "moving house").await.unwrap();
        daemon.shutdown().await;
    }

    // SF-5, the model-check window: a `grant revoke` that lands after the
    // re-issue's first look and before it takes `grant_ops` drops the row;
    // the re-issue then publishes nothing (mutation: no re-read).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_during_the_reissue_check_leaves_no_active_grant() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-sf5a").await;
        let _ = rotate_fully(&r).await;
        r.faults.hold_point("rotation_reissue_checked");
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the re-issue looked", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_reissue_checked".to_owned())
        })
        .await;
        h.revoke_grant(&r.a, "operator").await.unwrap();
        r.faults.release_point("rotation_reissue_checked");
        // The pass over the rows ended (it writes the record last).
        until_b("the re-issue pass ended", || {
            markers(&h).device_record.is_some()
        })
        .await;
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        assert!(
            stored_grants(&h)
                .iter()
                .all(|g| g.status == batonly_core::grant::GrantStatus::Revoked),
            "an Active grant was issued after the operator revoked"
        );
        daemon.shutdown().await;
    }

    // SF-5, the publish window: a `grant revoke` that arrives while the
    // re-issue holds `grant_ops` waits for it and then revokes the grant it
    // issued; it is never lost (mutation: no lock).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_during_the_publish_waits_and_revokes_the_new_grant() {
        let r = env("rot-sf5b").await;
        let _ = rotate_fully(&r).await;
        r.faults.hold_point("rotation_reissue_reread");
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the re-issue is about to publish", || {
            r.faults
                .command_log()
                .contains(&"start:rotation_reissue_reread".to_owned())
        })
        .await;
        let new_grant = markers(&h).journal[0].new_grant.clone();
        let (h2, a) = (h.clone(), r.a.clone());
        let revoking = tokio::spawn(async move { h2.revoke_grant(&a, "operator").await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !revoking.is_finished(),
            "the revoke did not wait for the re-issue"
        );
        r.faults.release_point("rotation_reissue_reread");
        let g = revoking.await.unwrap().unwrap();
        assert_eq!(g.grant_id.as_str(), new_grant);
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Revoked);
        assert!(
            stored_grants(&h)
                .iter()
                .all(|g| g.status == batonly_core::grant::GrantStatus::Revoked)
        );
        daemon.shutdown().await;
    }

    // N7: if the local finish could not clear the pending mark, the mark
    // survives to the new key; every resume path then clears it without
    // sending the old key's revision (here the local finish is skipped, as a
    // failed clear would, by marking step 8's cleanup done).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pending_revocation_that_survives_to_the_new_key_is_never_sent_under_it() {
        let r = env("rot-n7").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        // The revoke commits and its job is held: pending, never started.
        r.faults.hold_point("revoke_committed");
        let h2 = h.clone();
        let a = r.a.clone();
        let revoking = tokio::spawn(async move { h2.revoke_grant(&a, "operator").await });
        until_b("the revoke committed", || {
            r.faults
                .command_log()
                .contains(&"start:revoke_committed".to_owned())
        })
        .await;
        assert_eq!(
            h.orchestrator()
                .store()
                .pending_revocations()
                .unwrap()
                .len(),
            1
        );
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("promoted", || markers(&h).promoted).await;
        let g = stored_grants(&h).remove(0);
        h.orchestrator().release_audit_log(&g.grant_id);
        // The process dies with the job never started. The ticks are parked
        // first: dropping the held revoke frees its claim, which a running
        // tick would use to finish the revocation. No handle is left for
        // `kill` to wait for.
        r.faults.hold_ticker(true);
        r.faults.hold_safety(true);
        until_b("the ticks are parked", || {
            r.faults.ticker_parked() && r.faults.safety_parked()
        })
        .await;
        revoking.abort();
        let _ = revoking.await;
        r.faults.release_point("revoke_committed");
        drop(h);
        daemon.kill().await;
        assert!(
            !wire(&r.b_dir)
                .sent_kinds(&r.a)
                .unwrap()
                .contains(&"grant.revoke".to_owned())
        );

        {
            let w = wire(&r.b_dir);
            let key = batonly_connector::daemon::rotation_marks::META_KEY;
            let mut row: Value = serde_json::from_str(&w.meta(key).unwrap().unwrap()).unwrap();
            row["step8_cleaned"] = json!(true);
            w.set_meta(key, &row.to_string()).unwrap();
        }
        let again = restart_on_new_key(&r).await;
        let h = again.handle();
        // Give the ticks the chance to send it, as they would a pending one.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            h.orchestrator()
                .store()
                .pending_revocations()
                .unwrap()
                .is_empty()
        );
        assert!(
            !h.wire()
                .sent_kinds(&r.a)
                .unwrap()
                .contains(&"grant.revoke".to_owned()),
            "the old key's revision was sent under the new ID: {:?}",
            h.wire().sent_kinds(&r.a).unwrap()
        );
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|x| x.kind != "grant.revoke")
        );

        again.shutdown().await;
    }

    // S-30, 5a guard on the re-issue path: an unpairing recorded after the
    // re-issue's checks and before its store (the point the 5a tests use)
    // stores no grant, queues no `grant.issue`, and the row stays owed with
    // the typed refusal for the retry or the unpairing's drop (mutation: the
    // guard's unpairing check).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unpairing_recorded_before_the_reissue_store_gets_no_grant() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-5a-reissue").await;
        let _ = rotate_fully(&r).await;
        r.faults.hold_point("issue_before_store");
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        until_b("the re-issue is about to store", || {
            r.faults
                .command_log()
                .contains(&"start:issue_before_store".to_owned())
        })
        .await;
        let new_grant = markers(&h).journal[0].new_grant.clone();
        assert!(h.record_unpairing(&r.a).unwrap());
        r.faults.release_point("issue_before_store");
        // Refused (owed, with the reason) or already dropped by the
        // unpairing finishing (the peer is gone): never issued.
        until_b("the re-issue was refused", || {
            let row = &markers(&h).journal[0];
            row.error.is_some() || row.status == JournalStatus::Dropped
        })
        .await;
        let row = markers(&h).journal[0].clone();
        assert_ne!(row.status, JournalStatus::Issued);
        assert!(
            h.orchestrator()
                .store()
                .grant(&new_grant.parse().unwrap())
                .unwrap()
                .is_none(),
            "a grant was stored for a peer being unpaired"
        );
        assert!(
            h.wire()
                .pending_outbox()
                .unwrap()
                .iter()
                .all(|x| x.kind != "grant.issue")
        );
        daemon.shutdown().await;
    }

    // F-1: a grant that offers Mode 3 is not re-issued by a connector that no
    // longer has the sandbox for it: the row stays owed with the reason and no
    // grant is stored (mutation: no `mode3_not_ready` on the re-issue path).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_mode_3_grant_is_not_reissued_without_its_sandbox() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-f1").await;
        let (_new, old) = rotate_fully(&r).await;
        // The grant the old key signed offered Mode 3 (as when the sandbox
        // was configured); the connector now starts without one.
        let mut g = old.clone();
        g.revision = 3;
        g.status = batonly_core::grant::GrantStatus::Revoked;
        g.agents[0]
            .modes
            .push(batonly_core::types::Mode::AHostsExecution);
        g.mode3 = Some(batonly_core::grant::Mode3 { max_keep_s: 0 });
        plant_grant(&r, &g.sign(r.old_key.signing_key()).unwrap());
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        let new_grant = markers(&h).journal[0].new_grant.clone();
        until_b("the re-issue was refused", || {
            markers(&h).journal[0].error.is_some()
        })
        .await;
        let row = markers(&h).journal[0].clone();
        assert_eq!(row.status, JournalStatus::Owed);
        assert!(row.error.unwrap().contains("mode 3 is not set up"));
        assert!(
            h.orchestrator()
                .store()
                .grant(&new_grant.parse().unwrap())
                .unwrap()
                .is_none()
        );
        daemon.shutdown().await;
    }

    // N-2: a peer whose safety code check failed (unverified) gets no
    // re-issue; the row stays owed with the reason.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_unverified_peer_is_not_reissued_a_grant() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-n2").await;
        let _ = rotate_fully(&r).await;
        let dd = DataDir::new(&r.b_dir);
        let mut pin = dd.load_peer(&r.a).unwrap().unwrap();
        pin.record.safety_code_verified = false;
        dd.save_peer(&pin).unwrap();
        let daemon = start_quiet(&r).await;
        let h = daemon.handle();
        let new_grant = markers(&h).journal[0].new_grant.clone();
        until_b("the re-issue was refused", || {
            markers(&h).journal[0].error.is_some()
        })
        .await;
        let row = markers(&h).journal[0].clone();
        assert_eq!(row.status, JournalStatus::Owed);
        assert!(row.error.unwrap().contains("unverified"));
        assert!(
            h.orchestrator()
                .store()
                .grant(&new_grant.parse().unwrap())
                .unwrap()
                .is_none()
        );
        daemon.shutdown().await;
    }

    // N-1: a `grant revoke` whose first look found nothing owed, and whose
    // commit then finds the grant already revoked by 6a, still drops the
    // row: the operator's "do not re-issue" is honoured (mutation: no
    // second look).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_that_6a_overtakes_still_drops_the_row() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-n1").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point("revoke_after_owed_look");
        let (h2, a) = (h.clone(), r.a.clone());
        let revoking = tokio::spawn(async move { h2.revoke_grant(&a, "operator").await });
        until_b("the revoke looked", || {
            r.faults
                .command_log()
                .contains(&"start:revoke_after_owed_look".to_owned())
        })
        .await;
        // 6a journals and revokes the grant meanwhile.
        r.faults.hold_rotation_supersede(false);
        until_b("6a ran", || markers(&h).supersede_done).await;
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Owed);
        r.faults.release_point("revoke_after_owed_look");
        let g = revoking.await.unwrap().expect("the revoke is honoured");
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Revoked);
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        drop(h);
        daemon.shutdown().await;
    }

    // W-1: the first look finds nothing owed and the grant reads Active;
    // 6a then supersedes it before the revoke's commit, which finds it
    // already revoked: the row is dropped all the same (mutation: the second
    // look on that outcome).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoke_whose_grant_6a_supersedes_before_its_commit_still_drops_the_row() {
        use batonly_connector::daemon::own_rotation_grants::JournalStatus;
        let r = env("rot-w1").await;
        let daemon = start(&r).await;
        let h = daemon.handle();
        h.issue_tied(&r.a, &auto_spec()).await.unwrap();
        h.rotation_begin().await.unwrap();
        until_stage(&h, "allowlisted", Stage::NeedsSend).await;
        assert_eq!(h.rotation_send().await.unwrap(), Stage::AwaitingPush);
        until_b("every notice taken", || {
            h.rotation_status()
                .unwrap()
                .unwrap()
                .peers
                .iter()
                .all(|p| p.accepted)
        })
        .await;
        r.faults.hold_point("revoke_before_commit");
        let (h2, a) = (h.clone(), r.a.clone());
        let revoking = tokio::spawn(async move { h2.revoke_grant(&a, "operator").await });
        until_b("the revoke read the grant", || {
            r.faults
                .command_log()
                .contains(&"start:revoke_before_commit".to_owned())
        })
        .await;
        r.faults.hold_rotation_supersede(false);
        until_b("6a ran", || markers(&h).supersede_done).await;
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Owed);
        r.faults.release_point("revoke_before_commit");
        let g = revoking.await.unwrap().expect("the revoke is honoured");
        assert_eq!(g.status, batonly_core::grant::GrantStatus::Revoked);
        assert_eq!(markers(&h).journal[0].status, JournalStatus::Dropped);
        drop(h);
        daemon.shutdown().await;
    }
}

/// B5I-03: a doctor's `instance list` queued as the connector stopped is
/// dropped when the next one starts, however soon that is (not only after
/// the queue's age limit): the row is finished with the `lapsed` refusal and
/// the command never runs (a connector with no copies would answer
/// `no_copies`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_instance_list_is_dropped_at_the_next_start_not_run() {
    use batonly_connector::daemon::{CommandState, submit_command_observed};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("list-lapse-b"), scratch("list-lapse-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let first = start_b(&b_dir, &fake).await;
    first.shutdown().await;
    // Queued while nothing runs (the doctor's race: the connector stopped
    // after its check).
    let out = submit_command_observed(
        &b_dir,
        &json!({"op": "instance.list"}),
        Duration::from_millis(50),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(out, CommandOutcome::Queued(CommandState::NotRunning));
    // Restarted at once, well inside the queue's age limit.
    let second = start_b(&b_dir, &fake).await;
    let handle = second.handle();
    let wire = handle.wire();
    let n = wire.last_command_n().unwrap();
    let r = wire
        .command_result(n)
        .unwrap()
        .expect("finished at the start");
    assert_eq!(r["code"], "lapsed", "{r}");
    assert!(r.get("instances").is_none(), "it did not run: {r}");
    second.shutdown().await;
}

/// B5I-03: if the queued `instance.list` rows cannot be dropped at the
/// start, the start is refused (stable code), the row stays pending and
/// nothing runs; the next start that can drop it does so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_cannot_drop_a_queued_instance_list_is_refused() {
    use batonly_connector::daemon::{CommandState, submit_command_observed};
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("list-fault-b"), scratch("list-fault-a"));
    let (_b, _a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let first = start_b(&b_dir, &fake).await;
    first.shutdown().await;
    let out = submit_command_observed(
        &b_dir,
        &json!({"op": "instance.list"}),
        Duration::from_millis(50),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(out, CommandOutcome::Queued(CommandState::NotRunning));
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake.clone()));
    o.fail_dropping_queued_lists = true;
    let Err(e) = Daemon::start(o) else {
        panic!("the start is refused")
    };
    assert!(e.to_string().contains("queued_commands_not_dropped"), "{e}");
    // The row is still pending: it was neither run nor finished.
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    let n = wire.last_command_n().unwrap();
    assert!(wire.command_result(n).unwrap().is_none());
    drop(wire);
    // A start that can drop it does.
    let second = start_b(&b_dir, &fake).await;
    let handle = second.handle();
    let r = handle.wire().command_result(n).unwrap().expect("dropped");
    assert_eq!(r["code"], "lapsed", "{r}");
    second.shutdown().await;
}

/// #597 (review S-12, S-13, S-14): the real receive path (open, commit) with
/// the pairing changed between the two. A's request is sealed for B by the
/// real requester; the gate runs `edit` on B's loaded pin between B's open
/// and its commit. Returns the first outcome (with the gate) and the outcome
/// of the same envelope delivered again (without it).
async fn receive_with_edit(
    tag: &str,
    edit: impl Fn(&batonly_connector::daemon::DaemonHandle, &DeviceId) + Send + Sync + 'static,
) -> (ReceiveOutcome, ReceiveOutcome) {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch(&format!("{tag}-b")), scratch(&format!("{tag}-a")));
    let (b, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let daemon = start_b(&b_dir, &fake).await;
    daemon
        .handle()
        .issue_tied(&a_id, &auto_spec())
        .await
        .unwrap();
    let mut a = A::open(&a_dir).await;
    a.until("the grant", |r| r.grant(&b).unwrap().is_some())
        .await;
    daemon.shutdown().await;
    // B receives by hand: nothing is delivered by the relay meanwhile.
    let daemon = start_b_acting(&b_dir, &fake, false).await;
    send(&mut a, &b, "Hello");
    let sealed: Value =
        serde_json::from_slice(&a.req.store().outbox_pending().unwrap()[0].bytes).unwrap();
    let h = daemon.handle();
    let h2 = h.clone();
    let a2 = a_id.clone();
    h.set_receive_gate(Some(Arc::new(move || edit(&h2, &a2))));
    let first = h.receive_envelope(&sealed);
    h.set_receive_gate(None);
    // The ticker re-reads the peer files, so a tick between this delivery's
    // open and commit changes the pairing again and the commit refuses it
    // (`StoreFailed`, not acked, #597): the relay delivers it again, and so
    // does this, until it is taken or dropped. Slow hosts widen that window.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut second = h.receive_envelope(&sealed);
    while second == ReceiveOutcome::StoreFailed && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        second = h.receive_envelope(&sealed);
    }
    daemon.shutdown().await;
    (first, second)
}

/// A flag-only edit of the pin between open and commit: the commit succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flag_only_pin_edit_between_open_and_commit_commits() {
    let (first, second) = Box::pin(receive_with_edit("gate-flag", |h, a| {
        h.edit_pin(a, |r| r.own_device = true);
    }))
    .await;
    assert_eq!(first, ReceiveOutcome::Accepted);
    assert_eq!(second, ReceiveOutcome::Dropped(ErrorCode::Replay));
}

/// A relay-only change (the next connection would use the new relay) between
/// open and commit: the commit succeeds, so nothing is stranded on the old
/// relay (S-13).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_only_change_between_open_and_commit_commits() {
    let (first, _) = Box::pin(receive_with_edit("gate-relay", |h, a| {
        h.edit_pin(a, |r| r.relay = "wss://other-relay.example".into());
    }))
    .await;
    assert_eq!(first, ReceiveOutcome::Accepted);
}

/// The very same record installed again (a reload of the same file) between
/// open and commit: the commit succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_of_the_same_pin_between_open_and_commit_commits() {
    let (first, _) = Box::pin(receive_with_edit("gate-reload", |h, a| {
        let rec = h.pin_of(a).unwrap();
        h.install_pin(rec);
    }))
    .await;
    assert_eq!(first, ReceiveOutcome::Accepted);
}

/// A replacement pairing (another key) between open and commit: the commit is
/// refused and the envelope is not acknowledged (the peer is still paired);
/// delivered again, it commits under the new pairing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_change_between_open_and_commit_is_redelivered_not_lost() {
    let (first, second) = Box::pin(receive_with_edit("gate-key", |h, a| {
        h.edit_pin(a, |r| {
            let dk = batonly_core::crypto::DeviceKey::generate().unwrap();
            r.enc_key = batonly_core::crypto::EncKeyStatement::sign(
                &dk,
                &batonly_core::crypto::EncryptionSecret::generate()
                    .unwrap()
                    .public_key(),
                Timestamp::now(),
            );
        });
    }))
    .await;
    assert_eq!(
        first,
        ReceiveOutcome::StoreFailed,
        "not acked: the relay redelivers"
    );
    assert_eq!(
        second,
        ReceiveOutcome::Accepted,
        "committed under the new pairing"
    );
}

/// The peer unpaired between open and commit: the envelope is dropped,
/// and so is the same envelope delivered again. Both are dropped because
/// the sender is no longer paired (`UnknownSender`), not as a replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpair_between_open_and_commit_drops_the_envelope() {
    // The pin and its file go together under the peer files' lock, as in an
    // unpair: the ticker's reload can't put the pin back before the commit
    // (#1220), nor before the second delivery.
    let (first, second) = Box::pin(receive_with_edit(
        "gate-gone",
        batonly_connector::daemon::DaemonHandle::remove_pin,
    ))
    .await;
    assert_eq!(first, ReceiveOutcome::Dropped(ErrorCode::UnknownSender));
    assert_eq!(second, ReceiveOutcome::Dropped(ErrorCode::UnknownSender));
}

// ----------------------------------------------------------------------
// G4b (#1174): pairing as the sharer, over the control socket.

/// A control socket client.
struct Socket {
    c: batonly_connector::control_client::Stream,
    n: u32,
}

impl Socket {
    async fn open(b_dir: &Path) -> Self {
        use batonly_connector::control_client::{Stream, pointer_path};
        let pointer: Value =
            serde_json::from_slice(&std::fs::read(pointer_path(b_dir)).unwrap()).unwrap();
        let endpoint = std::path::PathBuf::from(pointer["path"].as_str().unwrap());
        let c = Stream::connect(&endpoint, T).await.unwrap();
        let mut s = Self { c, n: 0 };
        let hello = s
            .call(
                "hello",
                json!({"versions": [1], "client": "cli", "client_version": "0.1.0"}),
            )
            .await;
        let features = hello["result"]["features"].as_array().unwrap();
        assert!(features.contains(&json!("pairing")), "{hello}");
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

    /// `pair.state` until it is at `phase`.
    async fn until_phase(&mut self, phase: &str) -> Value {
        let deadline = tokio::time::Instant::now() + T;
        loop {
            let v = self.ok("pair.state", json!({})).await;
            if v["phase"] == phase {
                return v;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waiting for {phase}, at {v}"
            );
            assert!(
                v["phase"] != "failed" && v["phase"] != "paired",
                "waiting for {phase}, ended at {v}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// `pair.invite`, then the link from the first `pair.state`.
    async fn invite(&mut self) -> (String, String) {
        let made = self
            .ok("pair.invite", json!({"name": "Sam's computer"}))
            .await;
        assert!(!made.to_string().contains("batonly://"), "{made}");
        let first = self.ok("pair.state", json!({})).await;
        assert_eq!(first["phase"], "waiting", "{first}");
        (
            made["session"].as_str().unwrap().to_owned(),
            first["link"].as_str().unwrap().to_owned(),
        )
    }
}

/// A's side of the pairing: opens `link` and says the words match.
async fn join_link(link: &str, a_dir: &Path) -> Result<Paired, pairing::PairError> {
    let dd = DataDir::new(a_dir);
    let (id, _) = dd.identity(Timestamp::now()).unwrap();
    let payload = PairingPayload::parse_link(link).unwrap();
    let mut c = Client::connect(
        &payload.relay,
        id.device.signing_key(),
        &ClientOptions::default(),
    )
    .await
    .unwrap()
    .0;
    let device = Device {
        identity: &id,
        name: Some("Alex's laptop"),
        features: &[],
    };
    let r = pairing::join(
        payload,
        &mut c,
        device,
        &SaveUi { dir: dd },
        &pairing::Options::default(),
    )
    .await;
    c.close().await;
    r
}

async fn start_sharer(b_dir: &Path, relay: &Relay, limit: Option<Duration>) -> Daemon {
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    start_sharer_with(b_dir, relay, limit, fake).await
}

/// [`start_sharer`] on the runtime `fake`, which the test scripts.
async fn start_sharer_with(
    b_dir: &Path,
    relay: &Relay,
    limit: Option<Duration>,
    fake: FakeAdapter,
) -> Daemon {
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.control_socket = true;
    o.relay_url = Some(relay.url());
    if let Some(l) = limit {
        o.pair_limit = l;
    }
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    daemon
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_pairs_over_the_socket_and_issues_the_grant_at_admission() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("invite-b"), scratch("invite-a"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let h = daemon.handle();
    let mut s = Socket::open(&b_dir).await;
    let (session, link) = s.invite().await;
    // The link is handed out once, and one pairing runs at a time.
    let again = s.ok("pair.state", json!({})).await;
    assert!(again.get("link").is_none() && again.get("app_link").is_none());
    let second = s.call("pair.invite", json!({})).await;
    assert_eq!(second["code"], "pairing_in_progress", "{second}");

    let (joined, ()) = tokio::join!(join_link(&link, &a_dir), async {
        let asked = s.until_phase("words").await;
        assert_eq!(asked["peer"]["name"], "Alex's laptop");
        let words = asked["words"].clone();
        assert_eq!(words.as_array().unwrap().len(), 6);
        let decide = |words: Value| json!({"session": session, "matched": true, "words": words});
        let unconfirmed = s.call("pair.decide", decide(words.clone())).await;
        assert_eq!(unconfirmed["code"], "not_confirmed", "{unconfirmed}");
        let mut other = decide(json!(["a", "b", "c", "d", "e", "f"]));
        other["confirmed"] = json!(true);
        let other = s.call("pair.decide", other).await;
        assert_eq!(other["code"], "pair_not_asking", "{other}");
        let mut yes = decide(words);
        yes["confirmed"] = json!(true);
        s.ok("pair.decide", yes).await;
    });
    let joined = joined.unwrap();
    let done = s.until_phase("paired").await;
    let a_id = done["peer"]["device_id"].as_str().unwrap().to_owned();
    // The pair is in the connector's folder, and it is back on the relay.
    let peers = s.ok("peers.list", json!({})).await;
    assert!(peers.to_string().contains(&a_id), "{peers}");
    assert!(daemon.wait_connected(T).await, "back on the relay");
    assert_ne!(joined.record.device_id.to_string(), a_id);
    // N2 (C15): both sides said "Yes, the same", so the grant at
    // admission (N6) is issued at once; nothing is offered to choose from.
    assert_eq!(done["granted"], true, "{done}");
    assert!(done.get("offer").is_none(), "{done}");
    let a_dev: DeviceId = a_id.parse().unwrap();
    let g = h.grant_for(&a_dev).unwrap().unwrap();
    assert_eq!(g.status, GrantStatus::Active);
    let gv = g.to_value();
    let a = &gv["agents"][0];
    assert_eq!(a["modes"], json!([1]), "{gv}");
    assert_eq!(a["default_skill_policy"], "never", "{gv}");
    assert_eq!(a["plain_chat"], "auto", "{gv}");
    assert_eq!(gv["concurrent_tasks"], 2, "{gv}");
    assert_eq!(gv["caps"]["wall_clock_s"], 3600, "{gv}");
    // A second grant is not issued over it.
    let again = s
        .call(
            "grant.issue",
            json!({"peer": a_id, "spec": {"expect_new": true}, "confirmed": true}),
        )
        .await;
    assert!(again.get("code").is_some(), "{again}");
    daemon.shutdown().await;
}

/// "Always check new people with six words" (C15): off by default; on
/// (no yes needed) stops every invite link, link only (one nobody used has
/// its relay token closed, C82), and refuses `invite.make`, while the
/// six-word pairing still works; off needs the owner's yes, and links can
/// be made again. Kept across a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_six_word_check_leaves_only_the_words() {
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c15-six-words-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let off = s.ok("invite.six_words", json!({})).await;
    assert_eq!(off["on"], false, "{off}");
    // A link made before the switch.
    let (link_id, link) = invite_link(&mut s).await;
    // On asks nothing, and stops that link.
    let on = s.ok("invite.six_words_on", json!({})).await;
    assert_eq!(on["on"], true, "{on}");
    assert_eq!(on["stopped"], 1, "{on}");
    let read = s.ok("invite.six_words", json!({})).await;
    assert_eq!(read["on"], true, "{read}");
    // No link is made while it is on.
    let refused = s.call("invite.make", json!({"confirmed": true})).await;
    assert_eq!(refused["code"], "invite.six_words_on", "{refused}");
    // Nobody had used the link made before: its relay token is closed
    // (C82), so a friend's push on it is refused by the relay ("This link
    // no longer works" on the friend's side).
    until_b("the stopped link's token closed", || {
        relay_closed(&b_dir, &link_id)
    })
    .await;
    assert!(push_on_invite_token(&relay, &link).await.is_err());
    // The six-word pairing is still open.
    let made = s.ok("pair.invite", json!({})).await;
    s.ok("pair.cancel", json!({"session": made["session"]}))
        .await;
    s.until_phase("failed").await;
    assert!(daemon.wait_connected(T).await, "back on the relay");
    daemon.shutdown().await;

    // Kept across a restart; off widens, so it needs the owner's yes.
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let read = s.ok("invite.six_words", json!({})).await;
    assert_eq!(read["on"], true, "{read}");
    let unconfirmed = s.call("invite.six_words_off", json!({})).await;
    assert_eq!(unconfirmed["code"], "not_confirmed", "{unconfirmed}");
    let off = s
        .ok("invite.six_words_off", json!({"confirmed": true}))
        .await;
    assert_eq!(off["on"], false, "{off}");
    assert!(off.get("stopped").is_none(), "{off}");
    s.ok("invite.make", json!({"confirmed": true})).await;
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_ends_without_a_pair_and_the_connector_reconnects() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("noinvite-b"), scratch("noinvite-a"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;

    // Cancel.
    let (session, _) = s.invite().await;
    s.ok("pair.cancel", json!({"session": session})).await;
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "pair_cancelled", "{end}");
    assert!(daemon.wait_connected(T).await, "back after a cancel");
    let late = s
        .call(
            "pair.decide",
            json!({"session": session, "matched": false, "confirmed": true}),
        )
        .await;
    assert_eq!(late["code"], "pair_ended", "{late}");

    // The words don't match.
    let (session, link) = s.invite().await;
    let (joined, ()) = tokio::join!(join_link(&link, &a_dir), async {
        s.until_phase("words").await;
        s.ok(
            "pair.decide",
            json!({"session": session, "matched": false, "confirmed": true}),
        )
        .await;
    });
    assert!(joined.is_err());
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "self_mismatch", "{end}");
    assert!(daemon.wait_connected(T).await, "back after a mismatch");

    // The relay goes away.
    s.invite().await;
    let address: std::net::SocketAddr = relay
        .url()
        .trim_start_matches("ws://")
        .split('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    relay.running.shutdown().await.unwrap();
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "relay_unreachable", "{end}");
    let relay = Relay::start_at(address).await;
    assert!(daemon.wait_connected(T).await, "back after a lost relay");
    let peers = s.ok("peers.list", json!({})).await;
    assert!(!peers.to_string().contains("Alex"), "{peers}");
    daemon.shutdown().await;

    // Nobody answers in time.
    let daemon = start_sharer(&b_dir, &relay, Some(Duration::from_secs(2))).await;
    let mut s = Socket::open(&b_dir).await;
    s.invite().await;
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "pair_timeout", "{end}");
    assert!(daemon.wait_connected(T).await, "back after a timeout");
    daemon.shutdown().await;
}

// ----------------------------------------------------------------------
// C12 (#1413): invite links, held by the connector.

/// Whether the invites folder of `b_dir` holds a record file.
fn invite_records(b_dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(b_dir.join(batonly_connector::invites::DIR)) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            Path::new(n)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && n != "owner-name.json"
                && n != "six-words.json"
        })
        .collect()
}

/// A stranger's device pushes one sealed envelope to `owner` on the relay
/// token of `link`, as a friend's `invite.request` goes (invite.md §
/// Steps, 2). What it holds does not matter here: the relay sees only the
/// token.
/// Whether link `id`'s record says its relay token was closed (C82).
fn relay_closed(b_dir: &Path, id: &str) -> bool {
    let p = b_dir
        .join(batonly_connector::invites::DIR)
        .join(format!("{id}.json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v["relay_closed_at"].is_string())
}

async fn push_on_invite_token(
    relay: &Relay,
    link: &batonly_core::pairing::invite::InviteLink,
) -> Result<batonly_relay_client::frames::PushOk, ClientError> {
    use batonly_core::envelope::{self, Payload, SealParams};
    let j = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
    let mut jc = Client::connect(
        &relay.url(),
        j.device.signing_key(),
        &ClientOptions::default(),
    )
    .await
    .unwrap()
    .0;
    let now = Timestamp::now();
    let env = envelope::seal_payload(
        &SealParams {
            sender: &j.device,
            to: &link.device_id,
            recipient_enc_pk: &link.enc_pk,
            id: envelope::new_envelope_id(now).unwrap(),
            ts: u64::try_from(now.unix_millis()).unwrap(),
            ttl: 3600,
        },
        &Payload::new(1, "invite.request", serde_json::Map::new()),
    )
    .unwrap();
    let r = jc
        .push(&env.to_value(), Some(&link.relay_token().to_b64u()))
        .await;
    jc.close().await;
    r
}

/// C7 (#1408): the relay in this tree holds invite tokens. `invite.make`
/// opens the link's token at the relay for the link's 24 hours, and a
/// device that is not on the owner's allowlist can push on it. Stopping a
/// link nobody got in on closes its token (C82, #1751): the relay refuses
/// a push on it from then on (relay.md § pair.open and pair.close). The other ops answer as the
/// contract says. (A relay from before C7 refuses the token with
/// `relay.bad_request`, which the connector reports as
/// `invite.relay_too_old`; that mapping is tested against a fake relay.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invite_make_opens_its_token_at_the_relay() {
    use batonly_core::pairing::invite::{self, InviteLink};
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("invite-relay-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    // A link lets its holder in: making one needs the owner's yes.
    let unconfirmed = s.call("invite.make", json!({})).await;
    assert_eq!(unconfirmed["code"], "not_confirmed", "{unconfirmed}");
    let made = s.ok("invite.make", json!({"confirmed": true})).await;
    let id = made["invite"].as_str().unwrap().to_owned();
    assert_eq!(invite_records(&b_dir), vec![format!("{id}.json")]);
    // The link, once.
    let got = s.ok("invite.link", json!({"invite": id})).await;
    let link = InviteLink::parse_link(got["link"].as_str().unwrap()).unwrap();
    assert_eq!(link.relay, relay.url());
    assert_eq!(made["expires_at"], link.expires_at.to_string(), "{made}");
    let ahead = link.expires_at.unix_millis() - Timestamp::now().unix_millis();
    assert!(
        ahead > (invite::LIFETIME_SECS - 60) * 1000 && ahead <= invite::LIFETIME_SECS * 1000,
        "{ahead}"
    );
    let again = s.call("invite.link", json!({"invite": id})).await;
    assert_eq!(again["code"], "invite.link_gone", "{again}");
    // The token is open at the relay: a stranger's device gets through.
    push_on_invite_token(&relay, &link).await.unwrap();
    // Still connected.
    assert!(daemon.wait_connected(T).await);
    // The name, chosen and back.
    let named = s
        .ok("invite.name", json!({"name": "Sammy", "confirmed": true}))
        .await;
    assert_eq!(named["name"], "Sammy", "{named}");
    assert_eq!(named["from"], "chosen", "{named}");
    let back = s
        .ok("invite.name", json!({"computer": true, "confirmed": true}))
        .await;
    assert_ne!(back["from"], "chosen", "{back}");
    // Stopping every link: the one made, which nobody got in on, so its
    // relay token is closed (C82).
    let all = s.ok("invite.stop", json!({"all": true})).await;
    assert_eq!(all["stopped"], 1, "{all}");
    until_b("the stopped link's token closed", || {
        relay_closed(&b_dir, &id)
    })
    .await;
    assert!(push_on_invite_token(&relay, &link).await.is_err());
    // A link this computer never made.
    let unknown = s.call("invite.stop", json!({"link_ref": "nothing"})).await;
    assert_eq!(unknown["code"], "invite.unknown_link", "{unknown}");
    daemon.shutdown().await;
}

/// C82 (#1751): a link the owner stopped while nobody had used it frees
/// its place among the relay's 20 live invite tokens at once, so the 21st
/// link is made; without a stop, the 21st is refused
/// `invite.too_many_links`, and links never stopped keep counting. The
/// relay's hourly limit is raised here only so 22 links can be made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_link_nobody_used_frees_its_place() {
    use batonly_core::pairing::invite::TOKENS_PER_DEVICE;
    watchdog();
    let relay = Relay::start_with(
        "127.0.0.1:0".parse().unwrap(),
        Arc::new(MemoryMailbox::new()),
        |c| c.limits.pair_open_per_hour = 1000,
    )
    .await;
    let b_dir = scratch("invite-c82-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let mut ids = Vec::new();
    for _ in 0..TOKENS_PER_DEVICE {
        let made = s.ok("invite.make", json!({"confirmed": true})).await;
        ids.push(made["invite"].as_str().unwrap().to_owned());
    }
    // Twenty live and none stopped: the 21st is refused, in Dee's words.
    let full = s.call("invite.make", json!({"confirmed": true})).await;
    assert_eq!(full["code"], "invite.too_many_links", "{full}");
    assert!(
        full.to_string()
            .contains("stop a link that nobody has used"),
        "{full}"
    );
    // Stop one nobody used: its token is closed, and the 21st is made.
    let stopped = s.ok("invite.stop", json!({"invite": ids[0]})).await;
    assert_eq!(stopped["stopped"], 1, "{stopped}");
    until_b("the stopped link's token closed", || {
        relay_closed(&b_dir, &ids[0])
    })
    .await;
    s.ok("invite.make", json!({"confirmed": true})).await;
    // Twenty live again, none of them stopped: the next is refused.
    let full = s.call("invite.make", json!({"confirmed": true})).await;
    assert_eq!(full["code"], "invite.too_many_links", "{full}");
    // The others were never closed.
    assert!(ids[1..].iter().all(|id| !relay_closed(&b_dir, id)));
    daemon.shutdown().await;
}

/// C82: a stop whose `pair.close` cannot reach the relay is not dropped:
/// the link stays due and is closed once the relay answers again. A link
/// stopped while the connector was not running (as one stopped before
/// this version was) is closed at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_the_relay_missed_is_closed_later() {
    use batonly_connector::invites::{InviteStore, Withdrawal};
    use batonly_core::pairing::invite::InviteLink;
    watchdog();
    let mailbox = Arc::new(MemoryMailbox::new());
    let relay = Relay::start_with("127.0.0.1:0".parse().unwrap(), mailbox.clone(), |_| {}).await;
    let addr = relay.running.local_addr();
    let b_dir = scratch("invite-c82-retry-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let first = s.ok("invite.make", json!({"confirmed": true})).await["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = s.ok("invite.make", json!({"confirmed": true})).await["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    let dd = DataDir::new(&*b_dir);
    let store = InviteStore::open(&b_dir, Arc::new(dd.key_store().unwrap())).unwrap();
    let link: InviteLink = store.link(&first).unwrap();
    // The relay goes away; the stop is answered, the close cannot be sent.
    relay.running.shutdown().await.unwrap();
    let stopped = s.ok("invite.stop", json!({"invite": first})).await;
    assert_eq!(stopped["stopped"], 1, "{stopped}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!relay_closed(&b_dir, &first));
    // The relay is back, on the same address and the same tokens: the close
    // is sent, and a push on the link is refused.
    let relay = Relay::start_with(addr, mailbox.clone(), |_| {}).await;
    assert!(daemon.wait_connected(T).await);
    until_b("the missed close sent", || relay_closed(&b_dir, &first)).await;
    assert!(push_on_invite_token(&relay, &link).await.is_err());
    // At the next start: a link handed out and stopped while the connector
    // was not running (no close sent, as for one stopped before this
    // version), and a link made but never handed out (`second`, which
    // nobody can hold: it is withdrawn at the start, not deleted, so its
    // token is closed too) are both closed.
    let third = s.ok("invite.make", json!({"confirmed": true})).await["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    s.ok("invite.link", json!({"invite": third})).await;
    daemon.shutdown().await;
    store.withdraw(&third, Withdrawal::LinkOnly).unwrap();
    let (second_link, third_link) = (store.link(&second).unwrap(), store.link(&third).unwrap());
    assert!(!relay_closed(&b_dir, &second) && !relay_closed(&b_dir, &third));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    until_b("the closes sent at the start", || {
        relay_closed(&b_dir, &second) && relay_closed(&b_dir, &third)
    })
    .await;
    assert!(push_on_invite_token(&relay, &second_link).await.is_err());
    assert!(push_on_invite_token(&relay, &third_link).await.is_err());
    daemon.shutdown().await;
}

/// A link is held across a restart for its lifetime; one past it (and its
/// slack) is deleted with its secret, and one whose relay token never
/// opened is withdrawn at the start (C82: kept until its time, so its
/// token is closed in case it opened). "Stop all" withdraws a live link,
/// and that outlives a restart too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invite_links_are_kept_across_a_restart_and_swept_after_their_time() {
    use batonly_connector::invites::{InviteRecord, InviteStore, State};
    use batonly_core::crypto::KeyStore as _;
    use batonly_core::pairing::invite::InviteLink;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("invite-kept-b");
    std::fs::create_dir_all(&*b_dir).unwrap();
    let dd = DataDir::new(&*b_dir);
    let (id, _) = dd.identity(Timestamp::now()).unwrap();
    let keys = Arc::new(dd.key_store().unwrap());
    let store = InviteStore::open(&b_dir, keys.clone()).unwrap();
    let st = id.enc_keys.current_statement();
    let make = |made_at: Timestamp, open: bool| {
        let link = InviteLink::create(
            &relay.url(),
            id.device.device_id(),
            st.public_key().unwrap(),
            Some("Sam".into()),
            vec![],
            made_at,
        )
        .unwrap();
        let r = store.create(&link, st, made_at).unwrap();
        if open {
            store.update(&r.id, InviteRecord::opened).unwrap();
            store
                .update(&r.id, |r| {
                    r.handed_out = true;
                    Ok(())
                })
                .unwrap();
        }
        r.id
    };
    let now = Timestamp::now();
    let live = make(now, true);
    let expired = make(now.plus_seconds(-2 * 86_400), true);
    let opening = make(now, false);
    let entry = |id: &str| format!("invite-{id}");
    assert!(keys.get(&entry(&expired)).unwrap().is_some());

    let daemon = start_sharer(&b_dir, &relay, None).await;
    // At the start: the never-opened one is withdrawn and its token closed
    // (C82); the ticker sweeps the expired one, secret and record.
    let deadline = tokio::time::Instant::now() + T;
    while invite_records(&b_dir).len() != 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{:?}",
            invite_records(&b_dir)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut kept = vec![format!("{live}.json"), format!("{opening}.json")];
    kept.sort();
    let mut now_kept = invite_records(&b_dir);
    now_kept.sort();
    assert_eq!(now_kept, kept);
    assert!(keys.get(&entry(&expired)).unwrap().is_none());
    assert_eq!(store.get(&opening).unwrap().state, State::Withdrawn);
    until_b("the never-opened link's close", || {
        relay_closed(&b_dir, &opening)
    })
    .await;
    // Across a restart, the live link is the same link.
    let before = store.link(&live).unwrap().to_link();
    daemon.shutdown().await;
    let daemon = start_sharer(&b_dir, &relay, None).await;
    assert_eq!(
        store.link(&live).unwrap().to_link().as_str(),
        before.as_str()
    );
    assert_eq!(store.get(&live).unwrap().state, State::Open);
    // Stop all ("Remove everyone's access" uses it).
    let mut s = Socket::open(&b_dir).await;
    let all = s.ok("invite.stop", json!({"all": true})).await;
    assert_eq!(all["stopped"], 1, "{all}");
    daemon.shutdown().await;
    let daemon = start_sharer(&b_dir, &relay, None).await;
    assert_eq!(store.get(&live).unwrap().state, State::Withdrawn);
    // One link by its reference: already stopped.
    let mut s = Socket::open(&b_dir).await;
    let rf = batonly_connector::invites::link_ref(&before).unwrap();
    let again = s.ok("invite.stop", json!({"link_ref": rf})).await;
    assert_eq!(again["stopped"], 0, "{again}");
    daemon.shutdown().await;
}

// ----------------------------------------------------------------------
// C13 (#1414): the first device is let in, with what is switched on.

/// A friend's device on the raw protocol: the core's friend side
/// (`InviteJoining`) and a relay connection of its own. It reads every
/// envelope from the owner (it treats the owner as paired, so it sees what
/// the owner sends whatever its own side would admit).
struct Friend {
    id: batonly_core::crypto::DeviceIdentity,
    client: Client,
    seq: u64,
    got: Vec<(String, serde_json::Map<String, Value>)>,
}

impl Friend {
    async fn new(relay: &Relay) -> Self {
        let id = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
        let client = Client::connect(
            &relay.url(),
            id.device.signing_key(),
            &ClientOptions::default(),
        )
        .await
        .unwrap()
        .0;
        Self {
            id,
            client,
            seq: 0,
            got: Vec::new(),
        }
    }

    fn device(&self) -> DeviceId {
        self.id.device.device_id()
    }

    /// One attempt on `link` as `kind`: allow the owner, push one
    /// `invite.request` on the link's token. Returns the attempt.
    async fn ask(
        &mut self,
        link: &batonly_core::pairing::invite::InviteLink,
        kind: batonly_core::pairing::invite::JoinerKind,
    ) -> batonly_core::pairing::invite::InviteJoining {
        use batonly_core::envelope::{self, Payload, SealParams};
        let attempt = batonly_core::pairing::invite::InviteJoining::new(
            link.clone(),
            &self.id.device,
            self.id.enc_keys.current_statement(),
            kind,
            vec![],
            Timestamp::now(),
        )
        .unwrap();
        self.client.peers_allow(&link.device_id).await.unwrap();
        let now = Timestamp::now();
        self.seq += 1;
        let env = envelope::seal_payload(
            &SealParams {
                sender: &self.id.device,
                to: &link.device_id,
                recipient_enc_pk: &link.enc_pk,
                id: envelope::new_envelope_id(now).unwrap(),
                ts: u64::try_from(now.unix_millis()).unwrap(),
                ttl: attempt.request_ttl(now).unwrap(),
            },
            &Payload::new(self.seq, "invite.request", attempt.request().to_body()),
        )
        .unwrap();
        self.client
            .push(&env.to_value(), Some(&attempt.token().to_b64u()))
            .await
            .unwrap();
        attempt
    }

    /// Push `kind`/`body` to `owner` as an ordinary envelope (no token).
    async fn push(
        &mut self,
        link: &batonly_core::pairing::invite::InviteLink,
        kind: &str,
        body: Value,
    ) -> Result<batonly_relay_client::frames::PushOk, ClientError> {
        self.seq += 1;
        let env = seal_to(
            &self.id.device,
            &link.device_id,
            &link.enc_pk,
            self.seq,
            kind,
            body,
        );
        self.client.push(&env, None).await
    }

    /// Read what the owner sent until `done` holds of all of it.
    async fn until(
        &mut self,
        what: &str,
        owner: &DeviceId,
        mut done: impl FnMut(&[(String, serde_json::Map<String, Value>)]) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + T;
        let mut state = batonly_core::envelope::ReceiverState::default();
        loop {
            if done(&self.got) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}; got {:?}",
                self.got.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>()
            );
            let items = match self.client.fetch(0, 50).await {
                Ok((items, _)) => items,
                Err(ClientError::Relay { retry_after_ms, .. }) => {
                    let wait = retry_after_ms.unwrap_or(250).max(50);
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    continue;
                }
                Err(e) => panic!("fetch: {e}"),
            };
            let mut cursors = Vec::new();
            for d in items {
                cursors.push(d.cursor);
                let Some(env) = &d.env else { continue };
                let bytes = serde_json::to_vec(env).unwrap();
                let me = self.device();
                let is_paired = |x: &DeviceId| x == owner;
                let cx = batonly_core::envelope::OpenContext {
                    me: &me,
                    keys: &self.id.enc_keys,
                    is_paired: &is_paired,
                    provisional: &batonly_core::envelope::no_provisional,
                    state: &state,
                    now: Timestamp::now(),
                };
                if let Ok(o) = batonly_core::envelope::open(&bytes, &cx) {
                    let _ = state.commit(&o, Timestamp::now());
                    self.got
                        .push((o.payload.kind.clone(), o.payload.body.clone()));
                }
            }
            if !cursors.is_empty() {
                self.client.ack(&cursors).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    fn kinds(&self) -> Vec<&str> {
        self.got.iter().map(|(k, _)| k.as_str()).collect()
    }

    fn last(&self, kind: &str) -> Option<&serde_json::Map<String, Value>> {
        self.got
            .iter()
            .rev()
            .find(|(k, _)| k == kind)
            .map(|(_, b)| b)
    }
}

/// What a friend got from the owner: `(type, body)`, in order.
type Got = [(String, serde_json::Map<String, Value>)];

fn has(kind: &'static str) -> impl FnMut(&Got) -> bool {
    move |got| got.iter().any(|(k, _)| k == kind)
}

/// A live invite link made over the control socket, handed out once.
async fn invite_link(s: &mut Socket) -> (String, batonly_core::pairing::invite::InviteLink) {
    let made = s.ok("invite.make", json!({"confirmed": true})).await;
    let id = made["invite"].as_str().unwrap().to_owned();
    let got = s.ok("invite.link", json!({"invite": id})).await;
    let link = batonly_core::pairing::invite::InviteLink::parse_link(got["link"].as_str().unwrap())
        .unwrap();
    (id, link)
}

fn invite_store(b_dir: &Path) -> batonly_connector::invites::InviteStore {
    let keys = Arc::new(DataDir::new(b_dir).key_store().unwrap());
    batonly_connector::invites::InviteStore::open(b_dir, keys).unwrap()
}

/// Every event the socket has queued, by type.
async fn events_of(s: &mut Socket, kind: &str) -> Vec<Value> {
    events_of_any(s)
        .await
        .into_iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some(kind))
        .collect()
}

/// Every event the socket has queued.
async fn events_of_any(s: &mut Socket) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(v) = s.c.recv(Some(Duration::from_millis(300))).await {
        out.push(v.get("event").cloned().unwrap_or(Value::Object(v)));
    }
    out
}

/// invite.md § Steps 3 to 5: the first device to answer a live link is let
/// in with no action by the owner. It gets exactly the grant at admission
/// (N6): Mode 1 only, the skills switched on, plain questions, an hour a
/// card, two at once, 90 days. Its pin carries no name; the owner's app
/// hears "a device joined" with the kind and the link, never a name. A
/// task that asks the friend to pay (Mode 2) is refused with its code, and
/// a card passed spends the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_device_is_let_in_with_the_grant_at_admission() {
    use batonly_core::pairing::invite::{FriendEvent, JoinerKind, kind};
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-first-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let h = daemon.handle();
    let mut ev = Socket::open(&b_dir).await;
    ev.ok("events.subscribe", json!({})).await;
    let mut s = Socket::open(&b_dir).await;
    let (id, link) = invite_link(&mut s).await;
    let owner = link.device_id.clone();

    let mut phone = Friend::new(&relay).await;
    let mut attempt = phone.ask(&link, JoinerKind::Iphone).await;
    phone
        .until("the accept and the grant", &owner, |g| {
            let i = g.iter().position(|(k, _)| k == "invite.accept");
            i.is_some_and(|i| g[i..].iter().any(|(k, _)| k == "grant.issue"))
        })
        .await;
    // The accept verifies on the friend's side: the core saves the pair.
    let accept = phone.last(kind::ACCEPT).unwrap().clone();
    let ev_ = attempt
        .handle(
            &owner,
            &batonly_core::envelope::Payload::new(1, kind::ACCEPT, accept),
            Timestamp::now(),
        )
        .unwrap();
    assert!(matches!(ev_, FriendEvent::Paired(_)), "{ev_:?}");
    // The grant at admission, exactly.
    let g = h.grant_for(&phone.device()).unwrap().unwrap();
    assert_eq!(g.status, GrantStatus::Active);
    let gv = g.to_value();
    let a = &gv["agents"][0];
    assert_eq!(a["modes"], json!([1]), "{gv}");
    assert_eq!(a["default_skill_policy"], "never", "{gv}");
    assert_eq!(a["plain_chat"], "auto", "{gv}");
    // A skill the owner did not switch on is not listed at all (N6), so
    // the grant's `never` refuses it; never `ask`.
    assert_eq!(
        a.get("skills").cloned().unwrap_or_else(|| json!({})),
        json!({}),
        "{gv}"
    );
    assert_eq!(gv["concurrent_tasks"], 2, "{gv}");
    assert_eq!(gv["caps"]["wall_clock_s"], 3600, "{gv}");
    let days = (g.expires_at.unwrap().unix_millis() - Timestamp::now().unix_millis()) / 86_400_000;
    assert!((89..=90).contains(&days), "{days}");
    // Sent after the accept: the grant the friend's side keeps.
    let kinds = phone.kinds();
    let acc = kinds.iter().rposition(|k| *k == "invite.accept").unwrap();
    assert!(kinds[acc..].contains(&"grant.issue"), "{kinds:?}");
    // Its pin: no name, the link's relay; the link is held by it, as an
    // iPhone.
    let pin = DataDir::new(&*b_dir)
        .load_peer(&phone.device())
        .unwrap()
        .unwrap();
    assert_eq!(pin.record.name, None);
    assert_eq!(pin.record.relay, link.relay);
    // Listed as let in by a link, never as checked with six words.
    let listed = s.ok("peers.list", json!({})).await;
    let row = listed["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["peer"] == json!(phone.device()))
        .unwrap()
        .clone();
    assert_eq!(row["joined_by_link"], true, "{row}");
    assert_eq!(row["safety_code_verified"], false, "{row}");
    assert!(row.get("name").is_none(), "{row}");
    let rec = invite_store(&b_dir).get(&id).unwrap();
    assert_eq!(rec.state, batonly_connector::invites::State::Held);
    assert_eq!(rec.holder, Some(phone.device()));
    assert_eq!(rec.holder_kind, Some(JoinerKind::Iphone));
    // The owner's app: "a device joined", with the kind and the link.
    let joined = events_of(&mut ev, "invite.joined").await;
    assert_eq!(joined.len(), 1, "{joined:?}");
    assert_eq!(joined[0]["data"]["kind"], "iphone");
    assert_eq!(joined[0]["data"]["invite"], json!(id));
    assert!(joined[0]["data"].get("replaced").is_none(), "{joined:?}");
    assert!(events_of(&mut ev, "invite.replaced").await.is_empty());
    assert_eq!(joined[0]["peer"], json!(phone.device()));

    // Only the owner pays: a task asking for Mode 2 is refused.
    let mut task = unverified_task_request();
    task["task"]["grant_id"] = json!(g.grant_id);
    task["task"]["grant_revision"] = json!(g.revision);
    task["task"]["mode"] = json!(2);
    phone
        .push(&link, "a2a.request", Value::Object(task))
        .await
        .unwrap();
    phone
        .until("the refusal", &owner, |got| {
            got.iter().any(|(k, b)| {
                k == "a2a.response"
                    && Value::Object(b.clone())
                        .to_string()
                        .contains("mode_not_allowed")
            })
        })
        .await;
    // That was a card passed: the link is spent, and a second device is
    // told it was used.
    until_b("the link spent", || {
        invite_store(&b_dir).get(&id).unwrap().state == batonly_connector::invites::State::Spent
    })
    .await;
    let mut laptop = Friend::new(&relay).await;
    laptop.ask(&link, JoinerKind::Mac).await;
    laptop
        .until("the decline", &owner, has("invite.decline"))
        .await;
    assert_eq!(
        laptop.last("invite.decline").unwrap()["reason"],
        "link_used"
    );
    assert!(
        DataDir::new(&*b_dir)
            .load_peer(&laptop.device())
            .unwrap()
            .is_none()
    );
    let refused = events_of(&mut ev, "invite.refused").await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["data"]["reason"], "link_used");
    // C14: the notice names the device that holds the link (what "Remove"
    // acts on), as an iPhone; the Mac that tried is not named (N3).
    assert_eq!(refused[0]["peer"], json!(phone.device()), "{refused:?}");
    assert_eq!(refused[0]["data"]["kind"], "iphone", "{refused:?}");
    // The holder asking again is accepted again, nothing changing.
    phone.ask(&link, JoinerKind::Iphone).await;
    let before = phone
        .got
        .iter()
        .filter(|(k, _)| k == "invite.accept")
        .count();
    phone
        .until("a second accept", &owner, |g| {
            g.iter().filter(|(k, _)| k == "invite.accept").count() > before
        })
        .await;
    assert_eq!(
        invite_store(&b_dir).get(&id).unwrap().holder,
        Some(phone.device())
    );
    daemon.shutdown().await;
}

/// N3 (Sam, 14 Dec): two devices answering the same link at once end with
/// exactly one in: the second takes the place of the first, which is
/// removed completely (no pin, no grant) and told `replaced`. Nobody is
/// left half in. A device later still takes the place while no card was
/// passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_at_once_and_a_second_device_later() {
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-two-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let h = daemon.handle();
    let mut ev = Socket::open(&b_dir).await;
    ev.ok("events.subscribe", json!({})).await;
    let mut s = Socket::open(&b_dir).await;
    let (id, link) = invite_link(&mut s).await;
    let owner = link.device_id.clone();
    let (mut phone, mut tablet) = (Friend::new(&relay).await, Friend::new(&relay).await);
    // Both at once.
    let (_, _) = tokio::join!(
        phone.ask(&link, JoinerKind::Iphone),
        tablet.ask(&link, JoinerKind::Ipad)
    );
    let dd = DataDir::new(&*b_dir);
    let pinned = |d: &DeviceId| dd.load_peer(d).unwrap().is_some();
    // Both requests answered: the one let in last got an accept; the one
    // it replaced got `pair.remove` (and its accept too, unless the swap
    // came before the accept was pushed: what was not pushed is dropped).
    let answered = |g: &[(String, serde_json::Map<String, Value>)]| {
        g.iter()
            .any(|(k, _)| k == "invite.accept" || k == "pair.remove")
    };
    phone.until("an answer", &owner, answered).await;
    tablet.until("an answer", &owner, answered).await;
    until_b("one holder, pinned alone", || {
        let r = invite_store(&b_dir).get(&id).unwrap();
        r.holder.as_ref().is_some_and(pinned)
            && (pinned(&phone.device()) ^ pinned(&tablet.device()))
    })
    .await;
    // Settle: the one in holds the link and a live grant; the other holds
    // neither, and was told it was replaced.
    let holder = invite_store(&b_dir).get(&id).unwrap().holder.unwrap();
    let (inside, outside) = if holder == phone.device() {
        (&mut phone, &mut tablet)
    } else {
        (&mut tablet, &mut phone)
    };
    inside
        .until("its accept", &owner, has("invite.accept"))
        .await;
    outside
        .until("pair.remove replaced", &owner, has("pair.remove"))
        .await;
    assert_eq!(outside.last("pair.remove").unwrap()["reason"], "replaced");
    assert!(!pinned(&outside.device()));
    assert!(
        h.grant_for(&outside.device())
            .unwrap()
            .is_none_or(|g| g.status == GrantStatus::Revoked)
    );
    assert_eq!(
        h.grant_for(&inside.device()).unwrap().unwrap().status,
        GrantStatus::Active
    );
    // A third device later, before any card: it takes the place too.
    let mut laptop = Friend::new(&relay).await;
    laptop.ask(&link, JoinerKind::Mac).await;
    laptop
        .until("its accept", &owner, has("invite.accept"))
        .await;
    until_b("the laptop holds it", || {
        invite_store(&b_dir).get(&id).unwrap().holder == Some(laptop.device())
    })
    .await;
    let was_inside = inside.device();
    until_b("the earlier one is gone", || !pinned(&was_inside)).await;
    inside
        .until("pair.remove replaced", &owner, has("pair.remove"))
        .await;
    assert_eq!(inside.last("pair.remove").unwrap()["reason"], "replaced");
    // Nothing half in: exactly one pin and one live grant.
    let (peers, _) = dd.load_peers();
    assert_eq!(
        peers.len(),
        1,
        "{:?}",
        peers
            .iter()
            .map(|p| &p.record.device_id)
            .collect::<Vec<_>>()
    );
    // "Use it here" (C14): the device the laptop pushed out asks again on
    // the same link and takes it back the same way, no card having been
    // passed; the laptop is removed completely and told `replaced`.
    let removes = |g: &[(String, serde_json::Map<String, Value>)]| {
        g.iter().filter(|(k, _)| k == "pair.remove").count()
    };
    let (accepts_before, laptop_removes) = (
        inside
            .got
            .iter()
            .filter(|(k, _)| k == "invite.accept")
            .count(),
        removes(&laptop.got),
    );
    inside.ask(&link, JoinerKind::Iphone).await;
    inside
        .until("its accept again", &owner, |g| {
            g.iter().filter(|(k, _)| k == "invite.accept").count() > accepts_before
        })
        .await;
    laptop
        .until("pair.remove replaced", &owner, |g| {
            removes(g) > laptop_removes
        })
        .await;
    assert_eq!(laptop.last("pair.remove").unwrap()["reason"], "replaced");
    let back = inside.device();
    until_b("it holds the link again, the laptop gone", || {
        invite_store(&b_dir).get(&id).unwrap().holder == Some(back.clone())
            && !pinned(&laptop.device())
    })
    .await;
    assert_eq!(
        h.grant_for(&back).unwrap().unwrap().status,
        GrantStatus::Active
    );
    // The owner's notices (C14): one `invite.joined` for the first device
    // in, then one `invite.replaced` for every swap, each on the same link
    // (so it replaces that link's earlier notice), naming only the device
    // now in, and saying the device pushed out had passed nothing.
    // The notice goes after the accept: read until all three swaps came.
    let mut all = Vec::new();
    let deadline = tokio::time::Instant::now() + T;
    while all
        .iter()
        .filter(|e: &&Value| e["type"] == "invite.replaced")
        .count()
        < 3
    {
        assert!(tokio::time::Instant::now() < deadline, "{all:?}");
        all.extend(events_of_any(&mut ev).await);
    }
    let of = |t: &str| -> Vec<Value> { all.iter().filter(|e| e["type"] == t).cloned().collect() };
    let (joined, replaced) = (of("invite.joined"), of("invite.replaced"));
    assert_eq!(joined.len(), 1, "{joined:?}");
    assert_eq!(replaced.len(), 3, "{replaced:?}");
    for e in joined.iter().chain(&replaced) {
        assert_eq!(e["data"]["invite"], json!(id), "{e}");
    }
    for e in &replaced {
        assert_eq!(e["data"]["out_passed"], 0, "{e}");
    }
    let last = replaced.last().unwrap();
    assert_eq!(last["peer"], json!(back), "{last}");
    assert_eq!(last["data"]["kind"], "iphone", "{last}");
    assert_eq!(replaced[1]["peer"], json!(laptop.device()));
    assert_eq!(replaced[1]["data"]["kind"], "mac");
    daemon.shutdown().await;
}

/// Randy's review of C13 (blocking): the owner revoking a link friend's
/// grant ends its link too. Asking again on its own link is answered
/// `removed`, and no new grant is ever issued to it. And an admission cut
/// short on a link that then ended (here: stopped) is undone: the device is
/// unpaired, not left in with a grant and no accept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_link_friend_is_never_granted_again() {
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-revoked-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let h = daemon.handle();
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    let (id, link) = invite_link(&mut s).await;
    let owner = link.device_id.clone();
    let mut phone = Friend::new(&relay).await;
    phone.ask(&link, JoinerKind::Iphone).await;
    // The grant goes twice: once at admission (its flush can wait behind
    // another, so it may arrive after the accept too) and again after the
    // accept (`send_grant_and_cards`). Read the accept and both copies, so
    // nothing sent before the revoke counts as after it.
    phone
        .until("its accept and both copies of the grant", &owner, |g| {
            g.iter().any(|(k, _)| k == "invite.accept")
                && g.iter().filter(|(k, _)| k == "grant.issue").count() >= 2
        })
        .await;
    let dev = phone.device();
    until_b("admitted", || {
        invite_store(&b_dir).get(&id).unwrap().holder_admitted
    })
    .await;
    let first = h.grant_for(&dev).unwrap().unwrap();
    // The owner revokes its grant (the pin stays).
    let out = s
        .call("grant.revoke", json!({"peer": dev, "reason": "done"}))
        .await;
    assert_ne!(out["ok"], false, "{out}");
    until_b("revoked", || {
        h.grant_for(&dev)
            .unwrap()
            .is_some_and(|g| g.status == GrantStatus::Revoked)
    })
    .await;
    let r = invite_store(&b_dir).get(&id).unwrap();
    assert_eq!(r.state, batonly_connector::invites::State::Withdrawn);
    assert!(r.holder_removed);
    assert!(
        dd.load_peer(&dev).unwrap().is_some(),
        "a revoke keeps the pin"
    );
    // It asks again on its own link: removed, and no new grant.
    let before = phone.got.len();
    phone.ask(&link, JoinerKind::Iphone).await;
    phone
        .until("the decline", &owner, |g| {
            g[before..].iter().any(|(k, _)| k == "invite.decline")
        })
        .await;
    assert_eq!(phone.last("invite.decline").unwrap()["reason"], "removed");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let now = h.grant_for(&dev).unwrap().unwrap();
    assert_eq!(now.grant_id, first.grant_id, "a new grant was issued");
    assert_eq!(now.status, GrantStatus::Revoked);
    assert!(
        !phone.got[before..]
            .iter()
            .any(|(k, _)| k == "invite.accept" || k == "grant.issue"),
        "{:?}",
        phone.kinds()
    );

    // An admission cut short (no accept recorded) on a link that ends
    // before it is finished: the device is unpaired.
    let (id2, link2) = invite_link(&mut s).await;
    let mut tablet = Friend::new(&relay).await;
    tablet.ask(&link2, JoinerKind::Ipad).await;
    tablet
        .until("its accept", &owner, has("invite.accept"))
        .await;
    let t = tablet.device();
    until_b("admitted", || {
        invite_store(&b_dir).get(&id2).unwrap().holder_admitted
    })
    .await;
    // The pass that admitted it writes the record's mark first and the pin-side
    // note last (`invite_admit.rs`, `mark_admitted` then `note_admitted`). Wait
    // for the note, so that pass has written everything: cleared before it,
    // the note would be written back after the clearing below and the
    // admission would count as finished for good (issue #1904).
    let noted = format!("invite_admitted/{}", tablet.device());
    until_b("its admission noted", || {
        h.wire().meta(&noted).unwrap().is_some()
    })
    .await;
    // As if the process had stopped between the grant and the accept:
    // neither the record's mark nor the pin-side note was written. Stop it
    // first, so no cleanup pass can read the old mark while the files are
    // being made to look like that crash state, then start it again.
    drop(s);
    drop(h);
    daemon.shutdown().await;
    invite_store(&b_dir)
        .update(&id2, |r| {
            r.holder_admitted = false;
            Ok(())
        })
        .unwrap();
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    wire.delete_meta(&format!("invite_admitted/{}", tablet.device()))
        .unwrap();
    drop(wire);
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let h = daemon.handle();
    let mut s = Socket::open(&b_dir).await;
    let rf = batonly_connector::invites::link_ref(&link2.to_link()).unwrap();
    s.ok("invite.stop", json!({"link_ref": rf})).await;
    until_b("the unfinished admission undone", || {
        dd.load_peer(&t).unwrap().is_none()
    })
    .await;
    assert!(
        h.grant_for(&t)
            .unwrap()
            .is_none_or(|g| g.status == GrantStatus::Revoked)
    );
    daemon.shutdown().await;
}

/// [`start_sharer`], serving several requesters at once (each friend here
/// holds its own grant on the one agent).
async fn start_sharing_with_many(b_dir: &Path, relay: &Relay) -> Daemon {
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.control_socket = true;
    o.relay_url = Some(relay.url());
    o.sharing.multiple_requesters = true;
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    daemon
}

/// Randy's review of C13, round 2 (Should-fix 6): a device whose admission
/// a crash cut short (after its pin and its grant, before the accept) is
/// undone after a restart even when its link ran out long ago and the sweep
/// is due, or its invite record is gone: the sweep keeps such a record, and
/// the cleanup works from the pins. A friend whose admission was finished
/// stays in after its record goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_mid_admission_is_undone_after_expiry_and_a_restart() {
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-crash-expiry-b");
    let daemon = start_sharing_with_many(&b_dir, &relay).await;
    let h = daemon.handle();
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    let mut admitted = Vec::new();
    for kind in [JoinerKind::Iphone, JoinerKind::Ipad, JoinerKind::Mac] {
        let (id, link) = invite_link(&mut s).await;
        let mut f = Friend::new(&relay).await;
        f.ask(&link, kind).await;
        f.until("its accept", &link.device_id, has("invite.accept"))
            .await;
        until_b("admitted", || {
            invite_store(&b_dir).get(&id).unwrap().holder_admitted
        })
        .await;
        admitted.push((id, f.device()));
    }
    let [(phone_link, phone), (tablet_link, tablet), (mac_link, mac)] =
        <[_; 3]>::try_from(admitted).unwrap();
    for d in [&phone, &tablet, &mac] {
        assert_eq!(h.grant_for(d).unwrap().unwrap().status, GrantStatus::Active);
    }
    drop(h);
    daemon.shutdown().await;

    // While it is off: the phone and the tablet as if the process had
    // stopped after their pin and grant, before the accept (no mark, no
    // note). Every link ran out an hour ago, so the sweep is due at once;
    // the tablet's record is gone altogether. The Mac's admission was
    // finished.
    let store = invite_store(&b_dir);
    let past = Timestamp::now().plus_seconds(-3600);
    for (id, unfinished) in [
        (&phone_link, true),
        (&tablet_link, true),
        (&mac_link, false),
    ] {
        store
            .update(id, |r| {
                r.expires_at = past;
                if unfinished {
                    r.holder_admitted = false;
                }
                Ok(())
            })
            .unwrap();
    }
    store.discard(&tablet_link).unwrap();
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    // The Mac's pin-side note is gone too (as if the process stopped after
    // its mark and before its note): its record, past keeping, is kept
    // until the cleanup has read its mark, which writes the note back.
    for d in [&phone, &tablet, &mac] {
        wire.delete_meta(&format!("invite_admitted/{d}")).unwrap();
    }
    drop(wire);

    let daemon = start_sharing_with_many(&b_dir, &relay).await;
    let h = daemon.handle();
    for d in [&phone, &tablet] {
        until_b("the unfinished admission undone", || {
            dd.load_peer(d).unwrap().is_none()
        })
        .await;
        assert!(
            h.grant_for(d)
                .unwrap()
                .is_none_or(|g| g.status == GrantStatus::Revoked),
            "{d} kept a live grant"
        );
    }
    // The finished one stays in, its note written back from its record,
    // and then its record is swept.
    until_b("the Mac's note written back", || {
        h.wire()
            .meta(&format!("invite_admitted/{mac}"))
            .unwrap()
            .is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        dd.load_peer(&mac).unwrap().is_some(),
        "a finished friend was removed"
    );
    assert_eq!(
        h.grant_for(&mac).unwrap().unwrap().status,
        GrantStatus::Active
    );
    daemon.shutdown().await;
}

/// Randy's review of C13: a removal whose `HolderRemoved` write fails is
/// tried again until it is done, so the removed device is never let in
/// again on its own link. (Unix: the invites folder is made read-only.)
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withdrawal_that_could_not_be_written_is_tried_again() {
    use batonly_core::pairing::invite::JoinerKind;
    use std::os::unix::fs::PermissionsExt as _;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-withdraw-retry-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    let (id, link) = invite_link(&mut s).await;
    let owner = link.device_id.clone();
    let mut phone = Friend::new(&relay).await;
    phone.ask(&link, JoinerKind::Iphone).await;
    phone
        .until("its accept", &owner, has("invite.accept"))
        .await;
    let dev = phone.device();
    until_b("admitted", || {
        invite_store(&b_dir).get(&id).unwrap().holder_admitted
    })
    .await;
    let folder = b_dir.join(batonly_connector::invites::DIR);
    let mode = |m: u32| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o500);
    let listed = s.ok("peers.list", json!({})).await;
    let pin = listed["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["peer"] == json!(dev))
        .unwrap()["pin"]
        .clone();
    let out = s
        .ok(
            "peer.remove",
            json!({"peer": dev, "pin": pin, "confirmed": true}),
        )
        .await;
    assert_eq!(out["outcome"], "unpaired", "{out}");
    until_b("unpinned", || dd.load_peer(&dev).unwrap().is_none()).await;
    // The write failed: the link still names it as holder, not removed.
    assert!(!invite_store(&b_dir).get(&id).unwrap().holder_removed);
    mode(0o700);
    until_b("the withdrawal written on a later try", || {
        invite_store(&b_dir).get(&id).unwrap().holder_removed
    })
    .await;
    let before = phone.got.len();
    phone.ask(&link, JoinerKind::Iphone).await;
    phone
        .until("the decline", &owner, |g| {
            g[before..].iter().any(|(k, _)| k == "invite.decline")
        })
        .await;
    assert_eq!(phone.last("invite.decline").unwrap()["reason"], "removed");
    assert!(dd.load_peer(&dev).unwrap().is_none());
    daemon.shutdown().await;
}

/// Randy's review of C12: every removal path withdraws the holder's link
/// with `HolderRemoved`, so a removed holder is refused on its own link
/// (`removed`) and never let in again; whatever it pushes is dropped
/// unanswered. Paths: `peer.remove` (what `batonly pair remove` sends) and
/// the device's own `pair.remove`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_device_is_refused_on_its_own_link() {
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c13-removed-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    for path in ["peer.remove", "its own pair.remove"] {
        let (id, link) = invite_link(&mut s).await;
        let owner = link.device_id.clone();
        let mut phone = Friend::new(&relay).await;
        phone.ask(&link, JoinerKind::Iphone).await;
        phone
            .until("its accept", &owner, has("invite.accept"))
            .await;
        let dev = phone.device();
        until_b("pinned", || dd.load_peer(&dev).unwrap().is_some()).await;
        if path == "peer.remove" {
            let listed = s.ok("peers.list", json!({})).await;
            let pin = listed["peers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["peer"] == json!(dev))
                .unwrap()["pin"]
                .clone();
            let out = s
                .ok(
                    "peer.remove",
                    json!({"peer": dev, "pin": pin, "confirmed": true}),
                )
                .await;
            assert_eq!(out["outcome"], "unpaired", "{out}");
        } else {
            phone.push(&link, "pair.remove", json!({})).await.unwrap();
        }
        until_b("unpinned", || dd.load_peer(&dev).unwrap().is_none()).await;
        // The pin goes a moment before the link is withdrawn (a request in
        // between is answered `removed` all the same: its admission was
        // finished and it has no pin).
        until_b("withdrawn", || {
            invite_store(&b_dir).get(&id).unwrap().holder_removed
        })
        .await;
        let r = invite_store(&b_dir).get(&id).unwrap();
        assert_eq!(
            r.state,
            batonly_connector::invites::State::Withdrawn,
            "{path}"
        );
        assert!(r.holder_removed, "{path}");
        // On its own link again: refused as removed, never let in.
        let before = phone.got.len();
        phone.ask(&link, JoinerKind::Iphone).await;
        phone
            .until("the decline", &owner, |g| {
                g[before..].iter().any(|(k, _)| k == "invite.decline")
            })
            .await;
        assert_eq!(
            phone.last("invite.decline").unwrap()["reason"],
            "removed",
            "{path}"
        );
        // A task pushed on the token's leftover uses is dropped: no pin
        // comes back and nothing answers it.
        let _ = phone
            .push(
                &link,
                "a2a.request",
                Value::Object(unverified_task_request()),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(dd.load_peer(&dev).unwrap().is_none(), "{path}");
        assert!(
            !phone.got[before..]
                .iter()
                .any(|(k, _)| k == "invite.accept" || k == "a2a.response"),
            "{path}: {:?}",
            phone.kinds()
        );
    }
    daemon.shutdown().await;
}

/// Randy's review of C12 and C13, the other removal paths (C14): `batonly
/// pair remove` (the `peer.remove` command through the command queue), a
/// key change (the old key is forgotten) and the erase of the relay data
/// each withdraw the holder's link with its holder removed. The removed
/// device is refused on its own link (`removed`), and a device that opens
/// the link after it was removed is told the owner took it back
/// (`link_withdrawn`): the two have their own codes. (`peer.remove` over
/// the socket, the device's own `pair.remove` and a revoke have theirs in
/// the tests above.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_other_removal_path_withdraws_the_holders_link() {
    use batonly_connector::invites::{Answer, DeclineReason, State};
    use batonly_core::pairing::invite::{JoinerKind, Outcome};
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c14-paths-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    for path in ["batonly pair remove", "a key change", "the erase"] {
        let (id, link) = invite_link(&mut s).await;
        let owner = link.device_id.clone();
        let mut phone = Friend::new(&relay).await;
        phone.ask(&link, JoinerKind::Iphone).await;
        phone
            .until("its accept", &owner, has("invite.accept"))
            .await;
        let dev = phone.device();
        until_b("admitted", || {
            invite_store(&b_dir).get(&id).unwrap().holder_admitted
        })
        .await;
        match path {
            "batonly pair remove" => {
                let pinned = dd.load_peer(&dev).unwrap();
                let body = batonly_connector::daemon::unpair_command(&dev, pinned.as_ref());
                match submit_command(&b_dir, &body, T).await.unwrap() {
                    CommandOutcome::Done(v) => assert_eq!(v["outcome"], "unpaired", "{v}"),
                    CommandOutcome::Queued(st) => panic!("not run: {st:?}"),
                }
            }
            "a key change" => {
                let new = batonly_core::crypto::DeviceIdentity::generate(Timestamp::now()).unwrap();
                let r = batonly_core::pairing::Rotation::sign(
                    &phone.id.device,
                    &new.device,
                    new.enc_keys.current_statement(),
                    Timestamp::now(),
                )
                .unwrap();
                phone
                    .push(&link, "identity.update", json!({ "rotate": r }))
                    .await
                    .unwrap();
            }
            _ => {
                let p = match submit_command(
                    &b_dir,
                    &batonly_connector::daemon::erase::preview_body(),
                    T,
                )
                .await
                .unwrap()
                {
                    CommandOutcome::Done(v) => v,
                    CommandOutcome::Queued(st) => panic!("not run: {st:?}"),
                };
                let plan = p["plan_id"].as_str().unwrap().to_owned();
                match submit_command(
                    &b_dir,
                    &batonly_connector::daemon::erase::erase_body(true, &plan),
                    T,
                )
                .await
                .unwrap()
                {
                    CommandOutcome::Done(v) => assert_eq!(v["code"], "erased", "{v}"),
                    CommandOutcome::Queued(st) => panic!("not run: {st:?}"),
                }
            }
        }
        until_b("unpinned", || dd.load_peer(&dev).unwrap().is_none()).await;
        until_b("withdrawn with its holder removed", || {
            invite_store(&b_dir).get(&id).unwrap().holder_removed
        })
        .await;
        let r = invite_store(&b_dir).get(&id).unwrap();
        assert_eq!(r.state, State::Withdrawn, "{path}");
        assert_eq!(r.holder, Some(dev.clone()), "{path}");
        let now = Timestamp::now();
        let laptop = Friend::new(&relay).await;
        assert_eq!(
            r.answer(&dev, now, false),
            Answer::Decline(DeclineReason::Removed),
            "{path}"
        );
        assert_eq!(
            r.answer(&laptop.device(), now, false),
            Answer::Decline(DeclineReason::LinkWithdrawn),
            "{path}"
        );
        if path == "the erase" {
            // The relay forgot this computer's data, the link's token
            // with it: nothing more reaches the owner on this link. (It
            // is the last path: it also removes every device still in.)
            continue;
        }
        // Over the wire: the removed device is refused as removed, and a
        // later device is told the owner took the link back; each its own
        // code on the friend's side.
        let mut laptop = laptop;
        let before = phone.got.len();
        phone.ask(&link, JoinerKind::Iphone).await;
        phone
            .until("the decline", &owner, |g| {
                g[before..].iter().any(|(k, _)| k == "invite.decline")
            })
            .await;
        assert_eq!(
            phone.last("invite.decline").unwrap()["reason"],
            "removed",
            "{path}"
        );
        laptop.ask(&link, JoinerKind::Mac).await;
        laptop
            .until("the decline", &owner, has("invite.decline"))
            .await;
        assert_eq!(
            laptop.last("invite.decline").unwrap()["reason"],
            "link_withdrawn",
            "{path}"
        );
        assert!(dd.load_peer(&laptop.device()).unwrap().is_none(), "{path}");
        assert_ne!(
            Outcome::Declined(DeclineReason::Removed).code(),
            Outcome::Declined(DeclineReason::LinkWithdrawn).code()
        );
    }
    daemon.shutdown().await;
}

/// Randy's carry-over from C12 and C13 (C15): the device's key change (its
/// old key is forgotten), the owner's `grant.revoke` and the relay erase
/// (every device unpaired, over the socket) end the holder's link with
/// `HolderRemoved`, one pass per path. C14's test above takes `batonly pair
/// remove`, the key change and the erase through the command queue, with
/// the friend's side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_other_removal_path_ends_the_holders_link() {
    use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
    use batonly_core::pairing::Rotation;
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c15-removal-paths-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let dd = DataDir::new(&*b_dir);
    for path in ["a key change", "grant.revoke", "relay.erase"] {
        let (id, link) = invite_link(&mut s).await;
        let owner = link.device_id.clone();
        let mut phone = Friend::new(&relay).await;
        phone.ask(&link, JoinerKind::Iphone).await;
        phone
            .until("its accept", &owner, has("invite.accept"))
            .await;
        let dev = phone.device();
        until_b("admitted", || {
            invite_store(&b_dir).get(&id).unwrap().holder_admitted
        })
        .await;
        match path {
            "a key change" => {
                let new_key = DeviceKey::generate().unwrap();
                let enc = EncryptionSecret::generate().unwrap();
                let st = EncKeyStatement::sign(&new_key, &enc.public_key(), Timestamp::now());
                let r = Rotation::sign(&phone.id.device, &new_key, &st, Timestamp::now()).unwrap();
                phone
                    .push(&link, "identity.update", json!({"rotate": r}))
                    .await
                    .unwrap();
                until_b("the old key forgotten", || {
                    dd.load_peer(&dev).unwrap().is_none()
                })
                .await;
            }
            "grant.revoke" => {
                s.ok("grant.revoke", json!({"peer": dev, "reason": "test"}))
                    .await;
            }
            _ => {
                let plan = s.ok("relay.erase.preview", json!({})).await;
                s.ok(
                    "relay.erase",
                    json!({"plan_id": plan["plan_id"], "confirmed": true}),
                )
                .await;
                until_b("unpinned", || dd.load_peer(&dev).unwrap().is_none()).await;
            }
        }
        until_b(path, || {
            invite_store(&b_dir).get(&id).unwrap().holder_removed
        })
        .await;
        let r = invite_store(&b_dir).get(&id).unwrap();
        assert_eq!(
            r.state,
            batonly_connector::invites::State::Withdrawn,
            "{path}"
        );
    }
    daemon.shutdown().await;
}

/// C14 (Dee's "1 card it had passed was stopped."): a swap's
/// `invite.replaced` counts in `out_passed` only the cards the removal of
/// the device pushed out stopped. A card that came back before the swap is
/// not counted; one still running is, as its removal ends it. The swap here
/// can happen after cards only because the test puts the link back to
/// *held* each time, as when the write that spends a link fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn out_passed_counts_only_the_cards_the_removal_stopped() {
    use batonly_connector::invites::State;
    use batonly_core::pairing::invite::JoinerKind;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("c14-stopped-b");
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    // An answer with content: an empty one during the runtime's warm-up
    // is `runtime_not_ready`, not done.
    fake.script(Behaviour::Complete {
        after_polls: 0,
        artifacts: vec![batonly_core::a2a::Artifact {
            artifact_id: "answer".into(),
            name: None,
            description: None,
            parts: vec![batonly_core::a2a::Part::text("Done.")],
            metadata: None,
            extensions: vec![],
        }],
    });
    fake.script(Behaviour::Block);
    let daemon = start_sharer_with(&b_dir, &relay, None, fake).await;
    let h = daemon.handle();
    let mut ev = Socket::open(&b_dir).await;
    ev.ok("events.subscribe", json!({})).await;
    let mut s = Socket::open(&b_dir).await;
    let (id, link) = invite_link(&mut s).await;
    let owner = link.device_id.clone();
    let mut phone = Friend::new(&relay).await;
    phone.ask(&link, JoinerKind::Iphone).await;
    phone
        .until("its accept", &owner, has("invite.accept"))
        .await;
    let dev = phone.device();
    until_b("admitted", || {
        invite_store(&b_dir).get(&id).unwrap().holder_admitted
    })
    .await;
    let g = h.grant_for(&dev).unwrap().unwrap();
    let tasks = |state: batonly_core::a2a::TaskState| {
        h.orchestrator()
            .store()
            .list_tasks(&dev, None, Some(state), 10)
            .unwrap()
            .len()
    };
    let unspend = || {
        invite_store(&b_dir)
            .update(&id, |r| {
                r.state = State::Held;
                Ok(())
            })
            .unwrap();
    };
    let card = || {
        let mut t = unverified_task_request();
        t["task"]["grant_id"] = json!(g.grant_id);
        t["task"]["grant_revision"] = json!(g.revision);
        Value::Object(t)
    };
    // The first card comes back before any swap.
    phone.push(&link, "a2a.request", card()).await.unwrap();
    until_b("the first card done", || {
        tasks(batonly_core::a2a::TaskState::Completed) == 1
    })
    .await;
    unspend();
    // The second is still running when the link moves.
    phone.push(&link, "a2a.request", card()).await.unwrap();
    until_b("the second card running", || {
        invite_store(&b_dir).get(&id).unwrap().state == State::Spent
            && h.orchestrator().store().open_tasks().unwrap().len() == 1
    })
    .await;
    unspend();
    let mut laptop = Friend::new(&relay).await;
    laptop.ask(&link, JoinerKind::Mac).await;
    laptop
        .until("its accept", &owner, has("invite.accept"))
        .await;
    let mut all = Vec::new();
    let deadline = tokio::time::Instant::now() + T;
    while !all.iter().any(|e: &Value| e["type"] == "invite.replaced") {
        assert!(tokio::time::Instant::now() < deadline, "{all:?}");
        all.extend(events_of_any(&mut ev).await);
    }
    let replaced: Vec<&Value> = all
        .iter()
        .filter(|e| e["type"] == "invite.replaced")
        .collect();
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["peer"], json!(laptop.device()));
    // The running card, which the removal stopped; not the one done.
    assert_eq!(replaced[0]["data"]["out_passed"], 1, "{replaced:?}");
    assert!(h.orchestrator().store().open_tasks().unwrap().is_empty());
    let n = replaced[0]["data"]["out_passed"].as_u64().unwrap();
    assert_eq!(
        batonly_core::invite::words::swap_stopped(n).as_deref(),
        Some("1 card it had passed was stopped.")
    );
    daemon.shutdown().await;
}

/// Whether any file under `dir` holds `needle`.
fn a_file_holds(dir: &Path, needle: &str) -> Option<std::path::PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        if path.is_dir() {
            if let Some(p) = a_file_holds(&path, needle) {
                return Some(p);
            }
        } else if std::fs::read(&path)
            .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        {
            return Some(path);
        }
    }
    None
}

const LINK_CHILD: &str = "BATONLY_E2E_PAIR_LINK_CHILD";

/// The connector's side of [`pair_link_is_shown_once_and_written_nowhere`],
/// in its own process so that everything it prints can be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_link_child() {
    let Ok(secret_file) = std::env::var(LINK_CHILD) else {
        return;
    };
    watchdog();
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_writer(std::io::stderr)
        .try_init();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("link-b"), scratch("link-a"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut events = Socket::open(&b_dir).await;
    events.ok("events.subscribe", json!({})).await;
    let mut s = Socket::open(&b_dir).await;
    let (session, link) = s.invite().await;
    // The whole fragment, and the pairing secret inside it on its own.
    let fragment = link.split_once('#').unwrap().1.to_owned();
    let payload = PairingPayload::parse_link(&link).unwrap();
    let plain = payload.secret.to_b64u().to_string();
    // The same secret as someone else might print it (#1217 G4B3-N3).
    let bytes = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&plain)
            .unwrap()
    };
    let hex = bytes.iter().fold(String::new(), |mut hex, b| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let padded = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    };
    let secrets = [fragment, plain, hex, padded];
    std::fs::write(&secret_file, secrets.join("\n")).unwrap();
    let held = |dir: &Path| secrets.iter().find_map(|s| a_file_holds(dir, s));
    assert_eq!(held(&b_dir), None, "while pairing");
    let (joined, ()) = tokio::join!(join_link(&link, &a_dir), async {
        let asked = s.until_phase("words").await;
        s.ok(
            "pair.decide",
            json!({"session": session, "matched": true, "words": asked["words"], "confirmed": true}),
        )
        .await;
    });
    joined.unwrap();
    s.until_phase("paired").await;
    assert!(daemon.wait_connected(T).await);
    // Every event of the pairing, up to the connector being back.
    let mut seen = 0;
    while let Ok(v) = events.c.recv(Some(Duration::from_secs(3))).await {
        let line = Value::Object(v).to_string();
        assert!(
            !secrets.iter().any(|s| line.contains(s)),
            "an event holds the link"
        );
        seen += 1;
    }
    assert!(seen > 0, "no events");
    daemon.shutdown().await;
    assert_eq!(held(&b_dir), None, "after pairing");
    // The same search does read the folder: the saved pair is found by it.
    assert!(
        a_file_holds(&b_dir, "\"device_id\"").is_some(),
        "the search read nothing"
    );
}

/// The link is in no event, no file of the connector's folder (command
/// results and stores) and nothing the connector prints (what the service
/// writes as its log). It does NOT cover the app's `app.log`, and it runs
/// no log export: `batonly logs export` over both logs is tested in the
/// command line's `logs/tests.rs`
/// (`an_export_of_both_logs_holds_no_pairing_link_secret_path_or_login`).
#[test]
fn pair_link_is_shown_once_and_written_nowhere() {
    let dir = scratch("link-parent");
    std::fs::create_dir_all(&*dir).unwrap();
    let secret_file = dir.join("secret");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "pair_link_child", "--nocapture"])
        .env(LINK_CHILD, &secret_file)
        .output()
        .unwrap();
    let printed = [out.stdout, out.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    assert!(out.status.success(), "{printed}");
    let secrets = std::fs::read_to_string(&secret_file).unwrap();
    assert_eq!(secrets.lines().count(), 4);
    for secret in secrets.lines() {
        assert!(secret.len() > 20);
        assert!(!printed.contains(secret), "the connector printed the link");
    }
}

/// A `connector.stop` still queued when a connector starts was for an
/// earlier one: it is dropped, and the new connector stays up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_queued_before_the_start_does_not_stop_the_new_connector() {
    use batonly_connector::daemon::wait_for_end;
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("stale-stop-b");
    let out = batonly_connector::daemon::submit_command(
        &b_dir,
        &json!({"op": "connector.stop"}),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(matches!(out, CommandOutcome::Queued(_)), "{out:?}");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let ended = tokio::time::timeout(
        Duration::from_secs(3),
        wait_for_end(&daemon, std::future::pending::<()>()),
    )
    .await;
    assert!(ended.is_err(), "the new connector stopped: {ended:?}");
    daemon.shutdown().await;
}

/// A's side that answers the safety words only when the test says so.
struct GatedUi {
    dir: DataDir,
    answer: tokio::sync::watch::Receiver<Option<Decision>>,
}

impl PairingUi for GatedUi {
    fn confirm(&self, _c: Confirmation) -> impl Future<Output = Decision> + Send {
        let mut answer = self.answer.clone();
        async move {
            let a = answer.wait_for(Option::is_some).await;
            a.ok().and_then(|a| *a).unwrap_or(Decision::Cancel)
        }
    }

    fn persist(&self, paired: &Paired) -> Result<(), String> {
        self.dir
            .save_peer(&StoredPeer::from_paired(paired))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Opens `link` as A, answering what `answer` is set to.
fn join_gated(
    link: String,
    a_dir: std::path::PathBuf,
) -> (
    tokio::sync::watch::Sender<Option<Decision>>,
    tokio::task::JoinHandle<bool>,
) {
    let (tx, answer) = tokio::sync::watch::channel(None);
    let runtime = tokio::runtime::Handle::current();
    // The handshake's future is not `Send`.
    let joined = tokio::task::spawn_blocking(move || {
        runtime.block_on(async move {
            let dd = DataDir::new(&a_dir);
            let (id, _) = dd.identity(Timestamp::now()).unwrap();
            let payload = PairingPayload::parse_link(&link).unwrap();
            let options = ClientOptions::default();
            let mut c = Client::connect(&payload.relay, id.device.signing_key(), &options)
                .await
                .unwrap()
                .0;
            let device = Device {
                identity: &id,
                name: Some("Alex's laptop"),
                features: &[],
            };
            let ui = GatedUi { dir: dd, answer };
            let opts = pairing::Options::default();
            let r = pairing::join(payload, &mut c, device, &ui, &opts).await;
            c.close().await;
            r.is_ok()
        })
    });
    (tx, joined)
}

/// A second answer, an answer after a cancel, and the other device saying
/// the words don't match.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_decide_refuses_a_question_that_is_gone() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("decide-b"), scratch("decide-a"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let yes = |session: &str, words: &Value| json!({"session": session, "matched": true, "words": words, "confirmed": true});

    // Cancelled while the words are shown.
    let (session, link) = s.invite().await;
    let (_a, joined) = join_gated(link, a_dir.clone());
    let words = s.until_phase("words").await["words"].clone();
    s.ok("pair.cancel", json!({"session": session})).await;
    let late = s.call("pair.decide", yes(&session, &words)).await;
    assert_eq!(late["code"], "pair_ended", "{late}");
    s.until_phase("failed").await;
    assert!(!joined.await.unwrap());
    assert!(daemon.wait_connected(T).await);

    // Answered twice, then the other device declines.
    let (session, link) = s.invite().await;
    let (a, joined) = join_gated(link, a_dir.clone());
    let words = s.until_phase("words").await["words"].clone();
    // The shown words with something else among them are not the shown words
    // (#1217 G4B3-N1): the socket refuses the type, and the file queue, which
    // checks none, drops nothing from the list to make it fit.
    let mut mixed = words.clone();
    mixed.as_array_mut().unwrap().push(json!(5));
    let v = s.call("pair.decide", yes(&session, &mixed)).await;
    assert_eq!(v["code"], "bad_request", "{v}");
    let mut body = yes(&session, &mixed);
    body["op"] = json!("pair.decide");
    let queued = batonly_connector::daemon::submit_command(&b_dir, &body, T)
        .await
        .unwrap();
    let CommandOutcome::Done(v) = queued else {
        panic!("{queued:?}");
    };
    assert_eq!(v["code"], "pair_not_asking", "{v}");
    s.ok("pair.decide", yes(&session, &words)).await;
    let again = s.call("pair.decide", yes(&session, &words)).await;
    assert_eq!(again["code"], "pair_not_asking", "{again}");
    a.send_replace(Some(Decision::NoMatch));
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "peer_mismatch", "{end}");
    assert!(!joined.await.unwrap());
    assert!(daemon.wait_connected(T).await);
    daemon.shutdown().await;
}

/// What `pair.invite` refuses: a bad name, a key change under way, and an
/// erase under way (and the erase refuses while an invitation is open).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_refuses_what_it_must_not_run_beside() {
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("refuse-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;

    for name in ["two\nlines".to_owned(), "n".repeat(65)] {
        let v = s.call("pair.invite", json!({"name": name})).await;
        assert_eq!(v["code"], "bad_name", "{v}");
    }

    // An erase that outlasts the wait refuses the invitation.
    let held = daemon.hold_unpairings().await;
    let v = s.call("pair.invite", json!({})).await;
    assert_eq!(v["code"], "command_failed", "{v}");
    assert!(!DataDir::new(&b_dir).pairing_in_progress());

    // While an erase holds its lock, no pairing starts.
    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!DataDir::new(&b_dir).pairing_in_progress());
        drop(held);
    };
    let (made, ()) = tokio::join!(s.ok("pair.invite", json!({})), release);
    assert!(DataDir::new(&b_dir).pairing_in_progress());
    let erase = s
        .call("relay.erase", json!({"plan_id": "x", "confirmed": true}))
        .await;
    assert!(erase.to_string().contains("busy"), "{erase}");
    s.ok("pair.cancel", json!({"session": made["session"]}))
        .await;
    s.until_phase("failed").await;
    assert!(daemon.wait_connected(T).await);

    let ks = DataDir::new(&b_dir).key_store().unwrap();
    let now = common::test_now().plus_seconds(5);
    let p = batonly_core::crypto::DeviceIdentity::begin_rotation(&ks, now, now).unwrap();
    batonly_core::crypto::DeviceIdentity::mark_rotation_sent(&ks, &p.new_id()).unwrap();
    let v = s.call("pair.invite", json!({})).await;
    assert_eq!(v["code"], "key_rotation_running", "{v}");
    assert!(!DataDir::new(&b_dir).pairing_in_progress());
    daemon.shutdown().await;
}

/// A link nobody reads is withdrawn; an invitation queued before the start
/// is never opened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_unread_or_stale_is_not_left_open() {
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("unread-b");
    let queued = batonly_connector::daemon::submit_command(
        &b_dir,
        &json!({"op": "pair.invite"}),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(matches!(queued, CommandOutcome::Queued(_)), "{queued:?}");
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.control_socket = true;
    o.relay_url = Some(relay.url());
    o.pair_link_wait = Duration::from_secs(1);
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await);
    assert!(daemon.wait_connected(T).await);
    let mut s = Socket::open(&b_dir).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let state = s.ok("pair.state", json!({})).await;
    assert_eq!(state["phase"], "none", "{state}");
    // The first command of a new folder, dropped rather than run.
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    let dropped = wire.command_result(1).unwrap().expect("a result");
    assert_eq!(dropped["code"], "lapsed", "{dropped}");

    s.ok("pair.invite", json!({})).await;
    // Not read until well past the wait.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let end = s.ok("pair.state", json!({})).await;
    assert_eq!(end["phase"], "failed", "{end}");
    assert_eq!(end["code"], "pair_cancelled", "{end}");
    assert!(end.get("link").is_none(), "{end}");
    assert!(daemon.wait_connected(T).await);
    daemon.shutdown().await;
}

/// A relay address that can't be used is refused without quoting it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_does_not_quote_a_bad_relay_address() {
    watchdog();
    let b_dir = scratch("badrelay-b");
    let fake = FakeAdapter::new(caps(), Arc::new(batonly_connector::clock::SystemClock));
    let mut o = DaemonOptions::new(b_dir.clone(), agents(), Arc::new(fake));
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.control_socket = true;
    o.relay_url = Some("wss://user:hunter2@relay.invalid/".to_owned());
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await);
    // Queued first, so its stored result is row 1: that is what stays on
    // disk (#1217 G4B3-N2).
    let queued =
        batonly_connector::daemon::submit_command(&b_dir, &json!({"op": "pair.invite"}), T)
            .await
            .unwrap();
    assert!(matches!(queued, CommandOutcome::Done(_)), "{queued:?}");
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &batonly_connector::daemon::connector_dir(&b_dir).join("wire.sqlite"),
    )
    .unwrap();
    let stored = wire.command_result(1).unwrap().expect("a result");
    assert_eq!(stored["code"], "bad_relay", "{stored}");
    for held in ["hunter2", "relay.invalid"] {
        assert!(!stored.to_string().contains(held), "{stored}");
    }
    let mut s = Socket::open(&b_dir).await;
    let v = s.call("pair.invite", json!({})).await;
    assert_eq!(v["code"], "bad_relay", "{v}");
    assert!(!v.to_string().contains("hunter2"), "{v}");
    assert!(!v.to_string().contains("relay.invalid"), "{v}");
    daemon.shutdown().await;
}

/// #1207 G4B-S3: no invitation while a paired device's record can't be read,
/// or while another holder has the pairing lock (here a second guard of this
/// process).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_refuses_an_unreadable_record_and_a_held_lock() {
    watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("unreadable-b");
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;

    let held = DataDir::new(&b_dir).pairing_guard().unwrap();
    let v = s.call("pair.invite", json!({})).await;
    assert_eq!(v["code"], "pairing_in_progress", "{v}");
    drop(held);

    let peers = b_dir.join("peers");
    std::fs::create_dir_all(&peers).unwrap();
    std::fs::write(peers.join("damaged.json"), "not a record").unwrap();
    let v = s.call("pair.invite", json!({})).await;
    assert_eq!(v["code"], "peer_file_unreadable", "{v}");
    assert!(!DataDir::new(&b_dir).pairing_in_progress());
    let state = s.ok("pair.state", json!({})).await;
    assert_eq!(state["phase"], "none", "{state}");
    daemon.shutdown().await;
}

/// #1207 G4B-S3: an answer before there are words changes nothing, and a
/// cancel after the pair is made does not undo it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_answers_out_of_turn_change_nothing() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir) = (scratch("turn-b"), scratch("turn-a"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let (session, link) = s.invite().await;
    for matched in [true, false] {
        let early = s
            .call(
                "pair.decide",
                json!({"session": session, "matched": matched, "words": ["a", "b", "c", "d", "e", "f"], "confirmed": true}),
            )
            .await;
        assert_eq!(early["code"], "pair_not_asking", "{early}");
    }
    let state = s.ok("pair.state", json!({})).await;
    assert_eq!(state["phase"], "waiting", "{state}");

    let (joined, ()) = tokio::join!(join_link(&link, &a_dir), async {
        let words = s.until_phase("words").await["words"].clone();
        s.ok(
            "pair.decide",
            json!({"session": session, "matched": true, "words": words, "confirmed": true}),
        )
        .await;
    });
    joined.unwrap();
    let done = s.until_phase("paired").await;
    let a_id = done["peer"]["device_id"].as_str().unwrap().to_owned();
    s.ok("pair.cancel", json!({"session": session})).await;
    let after = s.ok("pair.state", json!({})).await;
    assert_eq!(after["phase"], "paired", "{after}");
    let peers = s.ok("peers.list", json!({})).await;
    assert!(peers.to_string().contains(&a_id), "{peers}");
    daemon.shutdown().await;
}

/// #1207 G4B-S3: a second device answering the link ends the pairing, and
/// neither device is saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_invite_ends_when_two_devices_answer_the_link() {
    watchdog();
    let relay = Relay::start().await;
    let (b_dir, a_dir, other_dir) = (scratch("two-b"), scratch("two-a"), scratch("two-other"));
    let daemon = start_sharer(&b_dir, &relay, None).await;
    let mut s = Socket::open(&b_dir).await;
    let (_, link) = s.invite().await;
    // The first device's answer is held while the second arrives.
    let (_a, first) = join_gated(link.clone(), a_dir.clone());
    s.until_phase("words").await;
    let second = join_link(&link, &other_dir).await;
    assert!(second.is_err(), "the second device paired");
    let end = s.until_phase("failed").await;
    assert_eq!(end["code"], "pair.link_leaked", "{end}");
    assert!(!first.await.unwrap(), "the first device paired");
    let peers = s.ok("peers.list", json!({})).await;
    // No device was saved, under any name.
    assert_eq!(peers["peers"], json!([]), "{peers}");
    assert!(daemon.wait_connected(T).await);
    daemon.shutdown().await;
}
