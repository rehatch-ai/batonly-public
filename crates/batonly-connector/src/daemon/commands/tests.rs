//! The command executor alone, under tokio's paused clock, with a gated fake
//! handler. No wall clock: `settle` advances virtual time only when every
//! task is idle. The daemon-level tests (real timeouts) are in
//! `tests/daemon_e2e.rs`.

#![allow(clippy::many_single_char_names)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, oneshot};

use super::{
    CONFIRM_POLICY, CONFIRMED_MAX_AGE_MS, Claims, CommandExecutor, CommandHandler, CommandLane,
    CommandSource, Confirm, Counters, Limits, ResultSink, Run, confirm_of, confirm_refusal,
    family_of, is_safety_op, key_of, lane_of_op, lapse_reason, now_ms, table_ops,
    with_user_confirmation,
};
use crate::daemon::wire::CommandRow;

/// How long one test may take in real time: they run on the paused clock
/// and take milliseconds; the bound is far past a loaded runner and far
/// short of the hour a hung mutant held the build lock for.
const HANG_LIMIT: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Fake {
    rows: Mutex<BTreeMap<i64, CommandRow>>,
    results: Mutex<BTreeMap<i64, Value>>,
    /// The per-command marks, and the oldest-running number.
    marks: Mutex<BTreeSet<i64>>,
    oldest: Mutex<Option<i64>>,
    gates: Mutex<HashMap<i64, Arc<Semaphore>>>,
    /// Command starts, in order.
    started: Mutex<Vec<i64>>,
    runs: Mutex<HashMap<i64, usize>>,
    /// Running now, and the most that ran together: all, and per key.
    active: Mutex<usize>,
    max_active: Mutex<usize>,
    key_active: Mutex<HashMap<String, usize>>,
    key_max: Mutex<HashMap<String, usize>>,
    senders: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    /// Commands whose result write panics.
    panic_finish: Mutex<BTreeSet<i64>>,
    /// What the handler was told: queued (number, lane), ended.
    queued_log: Mutex<Vec<(i64, CommandLane)>>,
    ended_log: Mutex<Vec<i64>>,
    #[allow(dead_code, reason = "held for its drop")]
    watchdog: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

struct Active(Arc<Fake>, String);
impl Drop for Active {
    fn drop(&mut self) {
        *self.0.active.lock().unwrap() -= 1;
        *self.0.key_active.lock().unwrap().get_mut(&self.1).unwrap() -= 1;
    }
}

impl Fake {
    fn new() -> Arc<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let test = std::thread::current().name().unwrap_or("?").to_owned();
        std::thread::spawn(move || {
            if rx.recv_timeout(HANG_LIMIT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "command test {test} ran past {HANG_LIMIT:?}: it is hung; ending the test run"
                );
                std::process::exit(101);
            }
        });
        Arc::new(Self {
            watchdog: Mutex::new(Some(tx)),
            ..Self::default()
        })
    }

    /// Queue command `n` with this op and peer; held at a gate if `gated`.
    fn add(&self, n: i64, op: &str, peer: Option<&str>, gated: bool) {
        let mut body = json!({"op": op, "n": n});
        if let Some(p) = peer {
            body["peer"] = json!(p);
        }
        self.add_body(n, body, gated);
    }

    /// Queue `body` as command `n`, with the person's yes added to a
    /// dialog op that has no `confirmed` of its own (as the CLI sends it):
    /// these tests are about lanes and order, not confirmation.
    fn add_body(&self, n: i64, mut body: Value, gated: bool) {
        body = with_user_confirmation(&body);
        self.add_raw(n, body, gated);
    }

    /// Queue `body` as command `n` exactly as given.
    fn add_raw(&self, n: i64, body: Value, gated: bool) {
        if gated {
            self.gates
                .lock()
                .unwrap()
                .insert(n, Arc::new(Semaphore::new(0)));
        }
        self.rows.lock().unwrap().insert(
            n,
            CommandRow {
                n,
                body,
                created_ms: now_ms(),
            },
        );
    }

    fn release(&self, n: i64) {
        self.gates.lock().unwrap()[&n].add_permits(1);
    }

    /// The numbers that started, sorted: which worker takes which command
    /// first is not fixed, only who may run together and in what order per
    /// key.
    fn started(&self) -> Vec<i64> {
        let mut v = self.started.lock().unwrap().clone();
        v.sort_unstable();
        v
    }

    /// The numbers that started, in the order they started.
    fn start_order(&self) -> Vec<i64> {
        self.started.lock().unwrap().clone()
    }

    fn finished(&self, n: i64) -> Option<Value> {
        self.results.lock().unwrap().get(&n).cloned()
    }

    fn unfinished(&self, n: i64) -> bool {
        self.rows.lock().unwrap().contains_key(&n)
    }

    fn marks(&self) -> (BTreeSet<i64>, Option<i64>) {
        (
            self.marks.lock().unwrap().clone(),
            *self.oldest.lock().unwrap(),
        )
    }

    fn max_active(&self) -> usize {
        *self.max_active.lock().unwrap()
    }

    fn key_max(&self, key: &str) -> usize {
        self.key_max.lock().unwrap().get(key).copied().unwrap_or(0)
    }
}

/// One value that is the source, the sink and the handler.
#[derive(Clone)]
struct Fk(Arc<Fake>);

impl CommandSource for Fk {
    fn pending(&self, limit: usize) -> Result<Vec<CommandRow>, String> {
        Ok(self
            .0
            .rows
            .lock()
            .unwrap()
            .values()
            .take(limit)
            .cloned()
            .collect())
    }

    fn is_pending(&self, n: i64) -> bool {
        self.0.rows.lock().unwrap().contains_key(&n)
    }
}

impl ResultSink for Fk {
    fn mark_running(&self, n: i64, oldest: i64) {
        self.0.marks.lock().unwrap().insert(n);
        *self.0.oldest.lock().unwrap() = Some(oldest);
    }
    fn unmark_running(&self, n: i64, oldest: Option<i64>) {
        self.0.marks.lock().unwrap().remove(&n);
        *self.0.oldest.lock().unwrap() = oldest;
    }
    fn finish(&self, n: i64, result: &Value) {
        assert!(
            !self.0.panic_finish.lock().unwrap().contains(&n),
            "the sink panics"
        );
        self.0.results.lock().unwrap().insert(n, result.clone());
        self.0.rows.lock().unwrap().remove(&n);
    }
}

impl CommandHandler for Fk {
    fn queued(&self, n: i64, lane: CommandLane, _body: &Value) {
        self.0.queued_log.lock().unwrap().push((n, lane));
    }

    fn ended(&self, n: i64) {
        self.0.ended_log.lock().unwrap().push(n);
    }

    fn run(&self, _n: i64, body: Value) -> BoxFuture<'static, Run> {
        let f = Arc::clone(&self.0);
        Box::pin(async move {
            let n = body["n"].as_i64().unwrap();
            let key = body["peer"].as_str().unwrap_or("*").to_owned();
            f.started.lock().unwrap().push(n);
            *f.runs.lock().unwrap().entry(n).or_default() += 1;
            {
                let mut a = f.active.lock().unwrap();
                *a += 1;
                let mut m = f.max_active.lock().unwrap();
                *m = (*m).max(*a);
                let mut ka = f.key_active.lock().unwrap();
                let c = ka.entry(key.clone()).or_default();
                *c += 1;
                let mut km = f.key_max.lock().unwrap();
                let e = km.entry(key.clone()).or_default();
                *e = (*e).max(*c);
            }
            let _active = Active(Arc::clone(&f), key);
            let gate = f.gates.lock().unwrap().get(&n).cloned();
            if let Some(g) = gate {
                g.acquire().await.unwrap().forget();
            }
            assert!(body.get("panic").is_none(), "the command panics");
            if body.get("defer").is_some() {
                let (tx, rx) = oneshot::channel();
                f.senders.lock().unwrap().insert(n, tx);
                return Run::Deferred(rx);
            }
            Run::Done(json!({"ok": true, "n": n}))
        })
    }
}

fn start(f: &Arc<Fake>) -> (CommandExecutor<Fk, Fk, Fk>, Arc<Claims>) {
    start_with(f, Limits::default(), Arc::new(Claims::default()))
}

fn start_with(
    f: &Arc<Fake>,
    limits: Limits,
    claims: Arc<Claims>,
) -> (CommandExecutor<Fk, Fk, Fk>, Arc<Claims>) {
    let fk = Fk(Arc::clone(f));
    let ex = CommandExecutor::start(
        Arc::new(fk.clone()),
        Arc::new(fk.clone()),
        Arc::new(fk),
        Arc::clone(&claims),
        limits,
    );
    (ex, claims)
}

type Ex = CommandExecutor<Fk, Fk, Fk>;

/// Let every task run until all are idle (virtual time only).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

async fn admit(ex: &Ex) {
    ex.admit();
    settle().await;
}

// ---------- the lane table ----------

#[test]
fn urgent_ops_are_the_listed_ones_and_the_rest_is_slow() {
    for op in [
        "sharing.resume",
        "relay.erase.preview",
        "instance.list",
        "starter.status",
        "starter.events",
        "starter.pause",
        "identity.rotation",
        "invite.stop",
        // C15: turning the six-word check on only ends links.
        "invite.six_words_on",
        // Commit-only since 4b: they return at their commit.
        "grant.revoke",
        "task.stop",
        "sharing.pause",
    ] {
        assert_eq!(lane_of_op(Some(op)), CommandLane::Urgent, "{op}");
    }
    for op in [
        "grant.issue",
        "task.approve",
        "relay.erase",
        "peer.own.set",
        // Awaits a runtime stop and the own-device lock: never urgent.
        "peer.own.clear",
        "starter.resume",
        "instance.reset",
        "identity.rotate",
        "identity.exclude",
        "identity.discard",
        // Returns at its commit only in 5b.
        "peer.remove",
    ] {
        assert_eq!(lane_of_op(Some(op)), CommandLane::Slow, "{op}");
    }
}

/// An op the table does not know, and a command with no op or a non-text
/// op, is slow: nothing runs urgent by omission.
#[test]
fn an_unknown_op_is_slow() {
    assert_eq!(lane_of_op(Some("something.new")), CommandLane::Slow);
    assert_eq!(lane_of_op(Some("")), CommandLane::Slow);
    assert_eq!(lane_of_op(None), CommandLane::Slow);
}

/// The safety commands are the four that end something, whatever their
/// lane: never refused for load.
#[test]
fn the_safety_ops_are_the_four_that_end_something() {
    for op in [
        "grant.revoke",
        "task.stop",
        "sharing.pause",
        "peer.remove",
        // C12: stopping invite links only ends them.
        "invite.stop",
        // C15: turning the six-word check on only ends links.
        "invite.six_words_on",
    ] {
        assert!(is_safety_op(Some(op)), "{op}");
    }
    for op in [
        "grant.issue",
        "sharing.resume",
        "starter.pause",
        "relay.erase",
    ] {
        assert!(!is_safety_op(Some(op)), "{op}");
    }
    assert!(!is_safety_op(None));
}

/// Whether `lit` is op-shaped: two or more `.`-separated words of lower
/// case letters and `_` (`grant.issue`, `relay.erase.preview`).
fn op_shaped(lit: &str) -> bool {
    lit.split('.').count() >= 2
        && lit
            .split('.')
            .all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
}

/// The op-shaped literals that `src` compares an op with. A literal counts
/// when it is followed, after any `)` and `,`, by `=>` or `|`
/// (`"a.b" =>`, `Some("a.b") =>`, `(Some("a.b"), ..) =>`, `"a.b" | "c.d"`);
/// when it is preceded by `Some(`, `|` or `==` (`op == Some("a.b")`, the
/// last literal of an or-pattern, `op == "a.b"`). No prefix list: whatever
/// family a new arm uses, it is found. A second check only: the executor
/// refuses an op with no `CONFIRM_POLICY` row whatever this scan finds
/// (`an_op_without_a_policy_row_is_refused_before_its_handler`).
fn match_arm_ops(src: &str) -> BTreeSet<String> {
    let parts: Vec<&str> = src.split('"').collect();
    let mut out = BTreeSet::new();
    for i in (1..parts.len().saturating_sub(1)).step_by(2) {
        let lit = parts[i];
        let after =
            parts[i + 1].trim_start_matches(|c: char| c.is_whitespace() || c == ')' || c == ',');
        let before = parts[i - 1].trim_end();
        let arm = after.starts_with("=>")
            || after.starts_with('|')
            || before.ends_with("Some(")
            || before.ends_with('|')
            || before.ends_with("==");
        if arm && op_shaped(lit) {
            out.insert(lit.to_owned());
        }
    }
    out
}

/// A new family nobody listed is still caught (S3, Randy), and so is each
/// shape of S3-bis: `Some("x") =>`, a tuple arm, the last literal of an
/// or-pattern, `op == Some("x")`, and an op of three words.
#[test]
fn the_arm_scan_needs_no_prefix_list() {
    let src = r#"match op { "brandnew.thing" => 1, "a.b" | "c.d" => 2, "not.an_op_text" , "x.json" if y => 3, _ => 0 }"#;
    let got = match_arm_ops(src);
    assert!(got.contains("brandnew.thing"));
    assert!(got.contains("a.b") && got.contains("c.d"));
    assert!(!got.contains("not.an_op_text"));
    assert!(!got.contains("x.json"));
    let shapes = [
        (r#"match op { Some("some.arm") => 1, _ => 0 }"#, "some.arm"),
        (
            r#"match (op, p) { (Some("tuple.arm"), Some(p)) => 1, _ => 0 }"#,
            "tuple.arm",
        ),
        (
            r#"match (op, p) { (Some("or.first" | "or.last"), None) => 1, _ => 0 }"#,
            "or.last",
        ),
        (
            r#"match (op, p) { (Some("or.first" | "or.last"), None) => 1, _ => 0 }"#,
            "or.first",
        ),
        (r#"if op == Some("eq.some") { 1 }"#, "eq.some"),
        (r#"if op == "eq.text" { 1 }"#, "eq.text"),
        (
            r#"match op { "three.word.op" => 1, _ => 0 }"#,
            "three.word.op",
        ),
        (
            r#"if let Some(op @ ("bound.one" | "bound.two")) = op { 1 }"#,
            "bound.two",
        ),
    ];
    for (src, op) in shapes {
        assert!(match_arm_ops(src).contains(op), "{op} not found in {src}");
    }
    // A text that is not an op is not counted, whatever follows it.
    assert!(match_arm_ops(r#"elog!("a.b c"); x("Not.op") => 1"#).is_empty());
}

/// Every op the daemon's command dispatch handles has a row in the table:
/// a new op added without a row fails here. The ops are read from the
/// source: the `OP_` constants of the modules, and the op literals of
/// `command_run`, `command_numbered` and `instance_command`. A second
/// check: the executor already refuses an op without a policy row.
#[test]
fn every_handled_op_has_a_row() {
    let consts: [(&str, &str); 12] = [
        ("peers", include_str!("../peers.rs")),
        ("invites_ctl", include_str!("../invites_ctl.rs")),
        ("reverify", include_str!("../reverify.rs")),
        ("control", include_str!("../control.rs")),
        ("own_device", include_str!("../own_device.rs")),
        ("starter_ctl", include_str!("../starter_ctl.rs")),
        ("own_rotation_ctl", include_str!("../own_rotation_ctl.rs")),
        ("supervise", include_str!("../supervise.rs")),
        ("erase", include_str!("../erase.rs")),
        ("pair_invite", include_str!("../pair_invite.rs")),
        ("box_tasks", include_str!("../box_tasks.rs")),
        ("mod", include_str!("../mod.rs")),
    ];
    let mut found: BTreeSet<String> = BTreeSet::new();
    for (name, src) in consts {
        for line in src.lines().filter(|l| l.contains("const OP_")) {
            let op = line.split('"').nth(1).unwrap_or_else(|| {
                panic!("{name}: no op text in {line}");
            });
            found.insert(op.to_owned());
        }
    }
    let m = include_str!("../mod.rs");
    let from = m
        .find("async fn command_run(self: &Arc<Self>, n: i64, body")
        .unwrap();
    let to = m.find("async fn sleep_or_stop").unwrap();
    let scanned = match_arm_ops(&m[from..to]);
    // S3-bis: the shapes the first scan missed are found.
    for op in ["task.approve", "task.deny", "grant.revoke", "config.undo"] {
        assert!(scanned.contains(op), "the scan misses {op}: {scanned:?}");
    }
    found.extend(scanned);
    assert!(found.len() >= 25, "the scan found too little: {found:?}");
    let table: BTreeSet<&str> = super::table_ops().collect();
    let missing = ops_without_a_row(&table, &found);
    assert!(
        missing.is_empty(),
        "ops handled but with no row in the lane table: {missing:?}"
    );
}

/// The ops of `found` that `table` has no row for.
fn ops_without_a_row(table: &BTreeSet<&str>, found: &BTreeSet<String>) -> Vec<String> {
    found
        .iter()
        .filter(|op| !table.contains(op.as_str()))
        .cloned()
        .collect()
}

/// The ops of `table` that `policy` has no row for, or more than one.
fn ops_without_one_policy(table: &[&str], policy: &[(&str, Confirm)]) -> Vec<String> {
    table
        .iter()
        .filter(|op| policy.iter().filter(|(o, _)| o == *op).count() != 1)
        .map(|op| (*op).to_owned())
        .collect()
}

/// Randy (S3-bis): the guard tests bite. Take one row out of the lane
/// table and `every_handled_op_has_a_row`'s check names that op; take one
/// out of `CONFIRM_POLICY` and `every_op_has_a_confirm_policy`'s check
/// names it. Every row is tried.
#[test]
fn removing_a_row_fails_the_guard_tests() {
    let table: Vec<&str> = table_ops().collect();
    let found: BTreeSet<String> = table.iter().map(|o| (*o).to_owned()).collect();
    assert_eq!(
        ops_without_one_policy(&table, CONFIRM_POLICY),
        Vec::<String>::new()
    );
    for op in &table {
        let fewer: BTreeSet<&str> = table.iter().copied().filter(|o| o != op).collect();
        assert_eq!(ops_without_a_row(&fewer, &found), vec![(*op).to_owned()]);
        let policy: Vec<(&str, Confirm)> = CONFIRM_POLICY
            .iter()
            .copied()
            .filter(|(o, _)| o != op)
            .collect();
        assert_eq!(
            ops_without_one_policy(&table, &policy),
            vec![(*op).to_owned()]
        );
    }
}

/// Randy (S3-bis): take an op's row out of `CONFIRM_POLICY` and the op is
/// refused `unknown_command`, even with `confirmed: true` and whichever
/// class it had: absence means refuse, never "never".
#[test]
fn an_op_whose_policy_row_is_removed_is_refused() {
    for (op, _) in CONFIRM_POLICY {
        let policy: Vec<(&str, Confirm)> = CONFIRM_POLICY
            .iter()
            .copied()
            .filter(|(o, _)| o != op)
            .collect();
        for body in [json!({"op": op}), json!({"op": op, "confirmed": true})] {
            let r = super::refusal_under(&policy, &body)
                .unwrap_or_else(|| panic!("{body} may run without its row"));
            assert_eq!(r["code"], "unknown_command", "{body}");
        }
        assert!(
            super::refusal_under(CONFIRM_POLICY, &json!({"op": op, "confirmed": true})).is_none(),
            "{op}"
        );
    }
}

/// `config.update` and `config.undo` (#387 PR H2) write a file: slow,
/// never the urgent lane, not safety ops, in no family.
#[test]
fn the_config_writes_are_slow() {
    for op in ["config.update", "config.undo"] {
        assert_eq!(lane_of_op(Some(op)), CommandLane::Slow, "{op}");
        assert!(!is_safety_op(Some(op)), "{op}");
        assert_eq!(family_of(Some(op)), None, "{op}");
        assert_eq!(confirm_of(op), Some(Confirm::Dialog), "{op}");
    }
}

#[test]
fn the_ops_of_one_subject_share_a_family() {
    assert_eq!(
        family_of(Some("sharing.resume")),
        family_of(Some("sharing.pause"))
    );
    assert_eq!(
        family_of(Some("peer.own.clear")),
        family_of(Some("peer.own.set"))
    );
    assert_eq!(
        family_of(Some("starter.pause")),
        family_of(Some("starter.resume"))
    );
    assert_eq!(
        family_of(Some("identity.rotate")),
        family_of(Some("identity.discard"))
    );
    assert_ne!(
        family_of(Some("identity.rotate")),
        family_of(Some("starter.pause"))
    );
    assert_eq!(family_of(Some("grant.issue")), None);
    assert_eq!(family_of(None), None);
    assert_ne!(
        family_of(Some("sharing.pause")),
        family_of(Some("starter.pause"))
    );
}

#[test]
fn a_command_is_ordered_by_its_peer_or_by_the_global_key() {
    assert_eq!(
        key_of(&json!({"peer": "A"})),
        key_of(&json!({"peer": "A", "x": 1}))
    );
    assert_ne!(key_of(&json!({"peer": "A"})), key_of(&json!({"peer": "B"})));
    assert_eq!(
        key_of(&json!({"op": "relay.erase"})),
        key_of(&json!({"peer": 7}))
    );
    assert_ne!(key_of(&json!({"peer": "A"})), key_of(&json!({"op": "x"})));
}

/// #1207 G4B-S3: an invitation that waited too long, or is dated after now,
/// is not opened. The wait is given, so no clock is read.
#[test]
fn an_invitation_that_waited_too_long_lapses() {
    use crate::daemon::{pair_invite, reverify};
    let body = json!({"op": pair_invite::OP_INVITE});
    for fresh in [0, reverify::COMMAND_MAX_AGE_MS] {
        assert!(lapse_reason(&body, fresh).is_none(), "{fresh}");
    }
    for stale in [-1, reverify::COMMAND_MAX_AGE_MS + 1] {
        assert!(lapse_reason(&body, stale).is_some(), "{stale}");
    }
}

#[test]
fn the_age_lapse_checks_are_the_old_ones() {
    use crate::daemon::{erase, own_device, peers, reverify, starter_ctl};
    let body = |op: &str| json!({"op": op});
    // Interactive re-verification: lapses only after waiting too long.
    assert!(lapse_reason(&body("reverify.respond"), reverify::COMMAND_MAX_AGE_MS + 1).is_some());
    assert!(lapse_reason(&body("reverify.respond"), reverify::COMMAND_MAX_AGE_MS).is_none());
    // B5I-03: the doctor's `instance.list` lapses after its bound, so one
    // queued as the connector stopped is not run at a later start.
    assert!(lapse_reason(&body("instance.list"), 1_000).is_none());
    assert!(lapse_reason(&body("instance.list"), super::INSTANCE_LIST_MAX_AGE_MS + 1).is_some());
    assert!(lapse_reason(&body("instance.purge"), 3_600_000).is_none());
    // An unpairing, an erase, an own-device mark: too old or from the future.
    for (op, max) in [
        (peers::OP_UNPAIR, peers::UNPAIR_MAX_AGE_MS),
        (erase::OP_ERASE, erase::ERASE_MAX_AGE_MS),
        (own_device::OP_SET, own_device::SET_MAX_AGE_MS),
        ("starter.set_budget", starter_ctl::MAX_AGE_MS),
    ] {
        assert!(lapse_reason(&body(op), max + 1).is_some(), "{op} old");
        assert!(lapse_reason(&body(op), -1).is_some(), "{op} future");
        assert!(lapse_reason(&body(op), 0).is_none(), "{op} fresh");
    }
    // Ops that may wait.
    for op in ["starter.pause", "grant.issue", "grant.revoke", "task.stop"] {
        assert!(lapse_reason(&body(op), 10_000_000).is_none(), "{op}");
    }
}

// ---------- confirmation (#387 PR E2, ui-contract.md § 5.6) ----------

/// The dialog ops of ui-contract.md § 5.6, as this PR classifies them.
const DIALOG_OPS: &[&str] = &[
    "box.task.start",
    "grant.issue",
    "task.approve",
    "sharing.resume",
    "peer.remove",
    "peer.confirm",
    "peer.own.set",
    "reverify.decide",
    "pair.decide",
    "relay.erase",
    "instance.export",
    "instance.reset",
    "instance.retry",
    "instance.purge",
    "starter.resume",
    "starter.reset",
    "starter.reset_day",
    "starter.set_budget",
    "config.update",
    "config.undo",
    "identity.rotate",
    "identity.exclude",
    "invite.make",
    "invite.name",
    "invite.six_words_off",
    "skill.switch_on",
    "sharing.something_else_on",
    "sharing.lookups_on",
    "card.files_on",
    "card.sentence_set",
    "sharing.ask_off",
];

fn dialog_ops() -> impl Iterator<Item = &'static str> {
    CONFIRM_POLICY
        .iter()
        .filter(|(_, c)| *c == Confirm::Dialog)
        .map(|(o, _)| *o)
}

fn never_ops() -> impl Iterator<Item = &'static str> {
    CONFIRM_POLICY
        .iter()
        .filter(|(_, c)| *c == Confirm::Never)
        .map(|(o, _)| *o)
}

/// Every op of the lane table has exactly one confirmation policy: a new
/// op can't be added unclassified.
#[test]
fn every_op_has_a_confirm_policy() {
    let table: Vec<&str> = table_ops().collect();
    let gaps = ops_without_one_policy(&table, CONFIRM_POLICY);
    assert!(
        gaps.is_empty(),
        "ops without exactly one confirmation policy: {gaps:?}"
    );
}

/// Every policy names an op of the lane table, once.
#[test]
fn every_confirm_policy_is_an_op() {
    let table: BTreeSet<&str> = table_ops().collect();
    let mut seen = BTreeSet::new();
    for (op, _) in CONFIRM_POLICY {
        assert!(table.contains(op), "{op} has a policy and no row");
        assert!(seen.insert(*op), "{op} has two policies");
    }
    assert_eq!(seen, table);
}

/// The dialog ops are § 5.6's, no more and no fewer.
#[test]
fn the_dialog_ops_are_the_contracts() {
    let dialog: BTreeSet<&str> = dialog_ops().collect();
    let want: BTreeSet<&str> = DIALOG_OPS.iter().copied().collect();
    assert_eq!(dialog, want);
    // The ones that only lower exposure, read or end something.
    for op in [
        "grant.revoke",
        "task.stop",
        "sharing.pause",
        "task.deny",
        "peer.own.clear",
        "reverify.start",
        "reverify.respond",
        "reverify.cancel",
        "relay.erase.preview",
        "instance.list",
        "starter.pause",
        "starter.status",
        "starter.events",
        "inbox.clear_set_aside",
        "notice.close",
        "notice.check_again",
        "peer.name",
        "identity.rotation",
        "identity.discard",
    ] {
        assert_eq!(confirm_of(op), Some(Confirm::Never), "{op}");
    }
    assert_eq!(confirm_of("something.new"), None);
}

/// A dialog op is refused `not_confirmed` without `confirmed: true`: no
/// field, `false`, the text `"true"`, the number 1, null. With the boolean
/// true it may run.
#[test]
fn a_dialog_op_needs_confirmed_true() {
    for op in dialog_ops() {
        for confirmed in [
            None,
            Some(json!(false)),
            Some(json!("true")),
            Some(json!(1)),
            Some(Value::Null),
        ] {
            let mut body = json!({"op": op, "peer": "A"});
            if let Some(c) = confirmed.clone() {
                body["confirmed"] = c;
            }
            let r = confirm_refusal(&body).unwrap_or_else(|| panic!("{body} ran"));
            assert_eq!(r["ok"], false, "{r}");
            assert_eq!(r["code"], "not_confirmed", "{r}");
            assert_eq!(r["reason"], "not_confirmed", "{r}");
            assert_eq!(r["params"], json!({}), "{r}");
            assert!(r["error"].as_str().unwrap().contains("update"), "{r}");
        }
        assert!(
            confirm_refusal(&json!({"op": op, "confirmed": true})).is_none(),
            "{op}"
        );
    }
}

/// A never op ignores `confirmed`, whatever it says.
#[test]
fn a_never_op_ignores_confirmed() {
    for op in never_ops() {
        for body in [
            json!({"op": op}),
            json!({"op": op, "confirmed": false}),
            json!({"op": op, "confirmed": "true"}),
            json!({"op": op, "confirmed": true}),
        ] {
            assert!(confirm_refusal(&body).is_none(), "{body}");
        }
    }
}

/// Fail closed (S3-bis): an op with no `CONFIRM_POLICY` row, a command
/// with no op, and one whose op is not a text are refused
/// `unknown_command`, with or without `confirmed: true`.
#[test]
fn an_op_without_a_policy_row_is_refused() {
    for body in [
        json!({"op": "something.new"}),
        json!({"op": "something.new", "confirmed": true}),
        json!({"op": "relay.erase.everything", "confirmed": true}),
        json!({"op": "Grant.Issue", "confirmed": true}),
        json!({"op": 7, "confirmed": true}),
        json!({"confirmed": true}),
        json!({}),
    ] {
        let r = confirm_refusal(&body).unwrap_or_else(|| panic!("{body} may run"));
        assert_eq!(r["code"], "unknown_command", "{body}");
        assert_eq!(r["ok"], false, "{body}");
    }
    // Every op of the lane table has a row, so none of them is refused so.
    for op in table_ops() {
        let r = confirm_refusal(&json!({"op": op, "confirmed": true}));
        assert!(r.is_none(), "{op}: {r:?}");
    }
}

/// The person's yes is added only to a dialog op with no answer of its own.
#[test]
fn with_user_confirmation_adds_the_yes_only_to_dialog_ops() {
    for op in dialog_ops() {
        let b = with_user_confirmation(&json!({"op": op, "peer": "A"}));
        assert_eq!(b, json!({"op": op, "peer": "A", "confirmed": true}));
        assert!(confirm_refusal(&b).is_none(), "{op}");
        let no = json!({"op": op, "confirmed": false});
        assert_eq!(
            with_user_confirmation(&no),
            no,
            "{op}: an explicit no stays"
        );
    }
    for op in never_ops() {
        let b = json!({"op": op});
        assert_eq!(with_user_confirmation(&b), b, "{op}");
    }
}

/// A confirmed dialog op lapses after 5 minutes in the queue, or when it
/// is dated after now; the ops with a shorter limit keep theirs; an op
/// without the yes and a never op are not lapsed by this rule.
#[test]
fn a_confirmed_op_lapses_after_five_minutes() {
    use crate::daemon::{erase, own_device, peers, reverify, starter_ctl};
    let yes = |op: &str| json!({"op": op, "confirmed": true});
    for op in dialog_ops() {
        assert!(lapse_reason(&yes(op), 0).is_none(), "{op} fresh");
        assert!(
            lapse_reason(&yes(op), CONFIRMED_MAX_AGE_MS + 1).is_some(),
            "{op} old"
        );
        assert!(lapse_reason(&yes(op), -1).is_some(), "{op} future");
    }
    // At the limit it still runs, for the ops with no shorter limit.
    for op in [
        "grant.issue",
        "task.approve",
        "sharing.resume",
        "instance.purge",
    ] {
        assert!(
            lapse_reason(&yes(op), CONFIRMED_MAX_AGE_MS).is_none(),
            "{op}"
        );
        assert!(
            lapse_reason(&json!({"op": op}), CONFIRMED_MAX_AGE_MS + 1).is_none(),
            "{op}: no yes, no lapse (it is refused `not_confirmed`)"
        );
    }
    // The shorter limits stand.
    for (op, max) in [
        ("peer.confirm", reverify::COMMAND_MAX_AGE_MS),
        ("reverify.decide", reverify::COMMAND_MAX_AGE_MS),
        (own_device::OP_SET, own_device::SET_MAX_AGE_MS),
        ("starter.resume", starter_ctl::MAX_AGE_MS),
    ] {
        assert!(max < CONFIRMED_MAX_AGE_MS, "{op}");
        assert!(lapse_reason(&yes(op), max + 1).is_some(), "{op}");
    }
    for (op, max) in [
        (peers::OP_UNPAIR, peers::UNPAIR_MAX_AGE_MS),
        (erase::OP_ERASE, erase::ERASE_MAX_AGE_MS),
    ] {
        assert!(lapse_reason(&yes(op), max).is_none(), "{op}");
        assert!(lapse_reason(&yes(op), max + 1).is_some(), "{op}");
    }
    // A never op with a yes may wait: the yes means nothing for it.
    for op in [
        "grant.revoke",
        "task.stop",
        "sharing.pause",
        "starter.pause",
    ] {
        assert!(lapse_reason(&yes(op), 10_000_000).is_none(), "{op}");
    }
}

// ---------- the executor ----------

/// An urgent command runs while both slow workers are held, and the third
/// slow command waits: two slow workers, no more.
#[tokio::test(start_paused = true)]
async fn an_urgent_command_runs_while_both_slow_workers_are_held() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    f.add(2, "grant.issue", Some("B"), true);
    f.add(3, "grant.issue", Some("C"), true);
    f.add(4, "starter.status", None, false);
    admit(&ex).await;
    assert!(f.finished(4).is_some(), "the urgent command ran");
    assert_eq!(f.started(), vec![1, 2, 4]);
    assert!(
        f.finished(3).is_none() && f.unfinished(3),
        "the third waits"
    );
    f.release(1);
    settle().await;
    assert_eq!(
        f.started(),
        vec![1, 2, 3, 4],
        "the freed worker takes the third"
    );
    f.release(2);
    f.release(3);
    settle().await;
    assert!((1..=4).all(|n| f.finished(n).is_some()));
}

/// An op the table does not know waits for a slow worker, behind two held
/// slow commands: it is not run urgent. Its handler never runs: the
/// executor refuses it `unknown_command` (fail closed, S3-bis).
#[tokio::test(start_paused = true)]
async fn an_unknown_op_waits_for_a_slow_worker() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    f.add(2, "grant.issue", Some("B"), true);
    f.add(3, "mystery.op", Some("C"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 2]);
    assert!(f.finished(3).is_none());
    f.release(1);
    f.release(2);
    settle().await;
    assert_eq!(f.finished(3).unwrap()["code"], "unknown_command");
    assert_eq!(f.started(), vec![1, 2], "the handler never saw it");
}

/// S3-bis: an op the handler would run but that has no `CONFIRM_POLICY`
/// row (wired in a shape no source scan reads) is refused before its
/// handler, even with `confirmed: true`. The fake handler runs every op it
/// is given, as a dispatcher with a forgotten row would.
#[tokio::test(start_paused = true)]
async fn an_op_without_a_policy_row_is_refused_before_its_handler() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    assert_eq!(confirm_of("wired.but_unlisted"), None);
    f.add_raw(
        1,
        json!({"op": "wired.but_unlisted", "n": 1, "confirmed": true}),
        false,
    );
    f.add_raw(2, json!({"n": 2, "confirmed": true}), false);
    admit(&ex).await;
    settle().await;
    for n in [1, 2] {
        let r = f.finished(n).unwrap_or_else(|| panic!("{n} not finished"));
        assert_eq!(r["code"], "unknown_command", "{n}: {r}");
    }
    assert!(f.started().is_empty(), "a handler ran: {:?}", f.started());
}

/// Two urgent commands never run together (one urgent worker).
#[tokio::test(start_paused = true)]
async fn the_urgent_worker_runs_one_command_at_a_time_in_order() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "starter.status", None, true);
    f.add(2, "starter.events", None, true);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2]);
    assert_eq!(f.max_active(), 1);
    f.release(2);
    settle().await;
}

/// The slow queue holds 32 waiting commands; the next is finished at once
/// with `queue_full`, its row done, nothing stuck. Two are running.
#[tokio::test(start_paused = true)]
async fn a_full_slow_queue_refuses_with_a_result_and_finishes_the_row() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    for n in 1..=2 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 2]);
    for n in 3..=35 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    admit(&ex).await;
    let r = f.finished(35).expect("the 35th is refused at once");
    assert_eq!(r["code"], "queue_full");
    assert_eq!(r["reason"], "queue_full", "old readers see `reason`");
    assert_eq!(r["ok"], false);
    assert!(r["params"].is_object(), "{r}");
    assert!(!f.unfinished(35), "its row is finished, not stuck");
    assert!((3..=34).all(|n| f.unfinished(n) && f.finished(n).is_none()));
    assert_eq!(claims.len(), 34, "35 is not claimed");
    // The refusal does not wedge the queue: the rest run as workers free up.
    for n in 1..=34 {
        f.release(n);
        settle().await;
    }
    assert!((1..=34).all(|n| f.finished(n).is_some_and(|r| r["ok"] == true)));
    assert!(claims.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_full_urgent_queue_refuses_too() {
    let f = Fake::new();
    let limits = Limits {
        urgent_queue: 2,
        ..Limits::default()
    };
    let (ex, _) = start_with(&f, limits, Arc::new(Claims::default()));
    f.add(1, "starter.status", None, true);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    for n in 2..=4 {
        f.add(n, "starter.status", None, true);
    }
    admit(&ex).await;
    // One running, two queued, the fourth refused.
    assert_eq!(f.finished(4).unwrap()["code"], "queue_full");
    assert!(f.finished(2).is_none() && f.finished(3).is_none());
    for n in 1..=3 {
        f.release(n);
        settle().await;
    }
    assert!((1..=3).all(|n| f.finished(n).is_some()));
}

/// Slow commands of one peer run one at a time in number order, whatever
/// order their gates open in; commands of another peer are not held up.
#[tokio::test(start_paused = true)]
async fn slow_commands_of_one_peer_keep_their_order_under_random_release() {
    for seed in [1u64, 7, 99] {
        let f = Fake::new();
        let (ex, _) = start(&f);
        let mut n = 0;
        for _ in 0..6 {
            for peer in ["A", "B"] {
                n += 1;
                f.add(n, "grant.issue", Some(peer), true);
            }
        }
        admit(&ex).await;
        let mut x = seed;
        let mut guard = 0;
        while f.results.lock().unwrap().len() < 12 {
            guard += 1;
            assert!(guard < 200, "stuck: {:?}", f.start_order());
            // Release a random command that has started and not finished.
            let live: Vec<i64> = f
                .start_order()
                .into_iter()
                .filter(|n| {
                    f.finished(*n).is_none() && f.gates.lock().unwrap()[n].available_permits() == 0
                })
                .collect();
            assert!(!live.is_empty(), "nothing running, {:?}", f.start_order());
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let pick = live[(x >> 33) as usize % live.len()];
            f.release(pick);
            settle().await;
            ex.admit();
        }
        for peer in ["A", "B"] {
            assert_eq!(
                f.key_max(peer),
                1,
                "seed {seed}: two {peer} commands ran together"
            );
            let mine: Vec<i64> = f
                .start_order()
                .into_iter()
                .filter(|n| (n % 2 == 1) == (peer == "A"))
                .collect();
            let mut sorted = mine.clone();
            sorted.sort_unstable();
            assert_eq!(mine, sorted, "seed {seed}: {peer} out of order");
        }
    }
}

/// Two peers run together, and a peer that is held does not hold up the
/// other (a later command of another peer passes an earlier waiting one).
#[tokio::test(start_paused = true)]
async fn two_peers_run_together_and_a_waiting_command_does_not_block_another_peer() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    f.add(2, "grant.issue", Some("A"), true);
    f.add(3, "grant.issue", Some("B"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 3], "A's second waits, B's passes it");
    assert!(f.finished(3).is_some());
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2, 3]);
    f.release(2);
    settle().await;
}

/// Commands that name no peer share the global key: two of them never run
/// together, though a worker is free; a peer's command runs beside them.
#[tokio::test(start_paused = true)]
async fn global_commands_never_overlap() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "relay.erase", None, true);
    f.add(2, "starter.reset", None, true);
    f.add(3, "grant.issue", Some("A"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 3], "the second global waits");
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2, 3]);
    f.release(2);
    settle().await;
    assert_eq!(f.key_max("*"), 1);
}

/// An urgent command does not overtake an earlier slow command of its own
/// family (`starter.reset` then `starter.pause` ends paused), but one of
/// another family runs at once.
#[tokio::test(start_paused = true)]
async fn an_urgent_command_waits_for_an_earlier_slow_one_of_its_family() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "starter.reset", None, true);
    f.add(2, "starter.pause", None, false);
    f.add(3, "sharing.resume", None, false);
    admit(&ex).await;
    assert_eq!(
        f.started(),
        vec![1, 3],
        "pause waits, the other family runs"
    );
    assert!(f.finished(2).is_none());
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2, 3]);
    assert!(f.finished(2).is_some());
}

/// The same, when the slow command is already RUNNING (not queued) as the
/// urgent one is admitted: it still waits for it.
#[tokio::test(start_paused = true)]
async fn an_urgent_command_waits_for_a_running_slow_one_of_its_family() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "starter.reset", None, true);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    f.add(2, "starter.pause", None, false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1], "pause waits for the running reset");
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2]);
    assert!(f.finished(2).is_some());
}

/// A slow command does not overtake an EARLIER urgent command of its own
/// family: `starter.pause` (urgent, held) then `starter.reset` (slow) ends
/// in that order, as the serial loop made it. Both when the urgent command is
/// already running and when both are admitted together.
#[tokio::test(start_paused = true)]
async fn a_slow_command_waits_for_an_earlier_urgent_one_of_its_family() {
    for together in [false, true] {
        let f = Fake::new();
        let (ex, _) = start(&f);
        f.add(1, "starter.pause", None, true);
        if !together {
            admit(&ex).await;
            assert_eq!(f.started(), vec![1]);
        }
        f.add(2, "starter.reset", None, false);
        f.add(3, "grant.issue", Some("A"), false);
        admit(&ex).await;
        assert_eq!(
            f.started(),
            vec![1, 3],
            "together={together}: the reset waits, another family runs"
        );
        assert!(f.finished(2).is_none());
        f.release(1);
        settle().await;
        assert_eq!(f.started(), vec![1, 2, 3], "together={together}");
        assert!(f.finished(2).is_some());
        let order = f.start_order();
        let pos = |n| order.iter().position(|x| *x == n).unwrap();
        assert!(pos(1) < pos(2));
    }
}

/// A restarted command loop starts a new executor on the same claims: the
/// busy keys and the open tickets of the old one still hold. A revoke for
/// peer P (here an unpairing, still a slow command) does not run beside the
/// issue for P the old executor still runs.
#[tokio::test(start_paused = true)]
async fn per_peer_order_survives_a_restarted_executor() {
    let f = Fake::new();
    let claims = Arc::new(Claims::default());
    let (first, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    f.add(1, "grant.issue", Some("P"), true);
    admit(&first).await;
    assert_eq!(f.started(), vec![1]);
    // The loop restarts: a new executor, the old one still running row 1.
    let (second, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    f.add(2, "peer.remove", Some("P"), false);
    f.add(3, "grant.issue", Some("Q"), false);
    admit(&second).await;
    assert_eq!(f.started(), vec![1, 3], "Q runs, P's unpairing waits");
    assert!(f.finished(2).is_none());
    // The old executor's command ends: the new executor's worker wakes.
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2, 3]);
    assert!(f.finished(2).is_some_and(|r| r["ok"] == true));
    assert!(claims.is_empty());
    assert_eq!(f.key_max("P"), 1, "never two for P together");
}

/// The same for the family rule: an urgent command of the new executor
/// waits for a slow command of its family that the old executor runs.
#[tokio::test(start_paused = true)]
async fn the_family_rule_survives_a_restarted_executor() {
    let f = Fake::new();
    let claims = Arc::new(Claims::default());
    let (first, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    f.add(1, "starter.reset", None, true);
    admit(&first).await;
    let (second, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    f.add(2, "starter.pause", None, false);
    admit(&second).await;
    assert_eq!(f.started(), vec![1], "pause waits for the old reset");
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1, 2]);
}

/// A command that makes B safer is never refused for a full slow queue: the
/// 33rd ordinary command is refused, a revoke at the same moment is queued
/// and runs.
#[tokio::test(start_paused = true)]
async fn a_safety_command_is_not_refused_when_the_slow_queue_is_full() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    for n in 1..=2 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    admit(&ex).await;
    for n in 3..=34 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    admit(&ex).await;
    f.add(35, "grant.issue", Some("P35"), false);
    f.add(36, "peer.remove", Some("X"), false);
    f.add(37, "peer.remove", Some("Y"), false);
    admit(&ex).await;
    assert_eq!(f.finished(35).unwrap()["code"], "queue_full");
    for n in 36..=37 {
        assert!(f.finished(n).is_none() && f.unfinished(n), "{n} is queued");
    }
    assert_eq!(
        claims.len(),
        36,
        "35 is not claimed, the two safety rows are"
    );
    for n in 1..=34 {
        f.release(n);
        settle().await;
    }
    for n in 36..=37 {
        assert!(f.finished(n).is_some_and(|r| r["ok"] == true), "{n} ran");
    }
    assert!(claims.is_empty());
}

/// Even a safety command has a memory backstop.
#[tokio::test(start_paused = true)]
async fn the_safety_backstop_still_bounds_memory() {
    let f = Fake::new();
    let limits = Limits {
        slow_queue: 1,
        safety_backstop: 3,
        ..Limits::default()
    };
    let (ex, _) = start_with(&f, limits, Arc::new(Claims::default()));
    for n in 1..=2 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    admit(&ex).await;
    for n in 3..=8 {
        f.add(n, "peer.remove", Some(&format!("R{n}")), true);
    }
    admit(&ex).await;
    let refused = (3..=8)
        .filter(|n| f.finished(*n).is_some_and(|r| r["code"] == "queue_full"))
        .count();
    assert_eq!(refused, 3, "three queued, the rest past the backstop");
}

/// The oldest-running number and the per-command marks, and every mark
/// removed at the end.
#[tokio::test(start_paused = true)]
async fn marks_hold_every_running_command_and_the_oldest_number() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(3, "grant.issue", Some("A"), true);
    f.add(5, "grant.issue", Some("B"), true);
    f.add(6, "starter.status", None, true);
    admit(&ex).await;
    assert_eq!(f.marks(), ([3, 5, 6].into(), Some(3)));
    f.release(3);
    settle().await;
    assert_eq!(f.marks(), ([5, 6].into(), Some(5)), "the old key moves up");
    f.release(5);
    f.release(6);
    settle().await;
    assert_eq!(f.marks(), (BTreeSet::new(), None));
}

/// A command that panics fails with a result, the worker goes on, and no
/// mark, key or claim is left.
#[tokio::test(start_paused = true)]
async fn a_panicking_command_fails_and_the_worker_goes_on() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add_body(
        1,
        json!({"op": "grant.issue", "peer": "A", "n": 1, "panic": true}),
        false,
    );
    f.add(2, "grant.issue", Some("A"), false);
    f.add_body(
        3,
        json!({"op": "starter.status", "n": 3, "panic": true}),
        false,
    );
    f.add(4, "starter.events", None, false);
    admit(&ex).await;
    for n in [1, 3] {
        let r = f.finished(n).unwrap();
        assert_eq!(r["ok"], false);
        assert_eq!(r["code"], "command_failed", "{r}");
        assert_eq!(r["reason"], "command_failed", "{r}");
        assert!(
            r["error"]
                .as_str()
                .unwrap()
                .contains("failed while running")
        );
    }
    assert!(
        f.finished(2).is_some_and(|r| r["ok"] == true),
        "A's next runs"
    );
    assert!(
        f.finished(4).is_some_and(|r| r["ok"] == true),
        "the urgent worker lives"
    );
    assert_eq!(f.marks(), (BTreeSet::new(), None));
    assert!(claims.is_empty());
    assert_eq!(ex.health().workers_down, 0);
}

/// A command that waited past its age is not run: `lapsed`, whatever lane.
#[tokio::test(start_paused = true)]
async fn a_lapsed_command_is_finished_and_not_run() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "relay.erase", None, false);
    f.rows.lock().unwrap().get_mut(&1).unwrap().created_ms =
        now_ms() - crate::daemon::erase::ERASE_MAX_AGE_MS - 1;
    f.add(2, "relay.erase", None, false);
    admit(&ex).await;
    let r = f.finished(1).unwrap();
    assert_eq!(
        (r["ok"].clone(), r["code"].clone()),
        (json!(false), json!("lapsed"))
    );
    assert_eq!(f.started(), vec![2], "the lapsed one never ran");
    assert_eq!(f.marks(), (BTreeSet::new(), None));
}

/// The executor refuses every dialog op without `confirmed: true` before
/// its handler runs (nothing is changed), whatever the source queued: no
/// field, `false` and the text `"true"` alike. With the boolean true it
/// runs, and a never op runs without it.
#[tokio::test(start_paused = true)]
async fn the_executor_refuses_a_dialog_op_without_confirmed() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    let mut n = 0;
    let mut refused = Vec::new();
    let mut ran = Vec::new();
    for op in dialog_ops() {
        for confirmed in [None, Some(json!(false)), Some(json!("true"))] {
            n += 1;
            let mut body = json!({"op": op, "n": n});
            if let Some(c) = confirmed {
                body["confirmed"] = c;
            }
            f.add_raw(n, body, false);
            refused.push(n);
        }
        n += 1;
        f.add_raw(n, json!({"op": op, "n": n, "confirmed": true}), false);
        ran.push(n);
        // A few at a time: the queue bounds are not what is tested here.
        admit(&ex).await;
    }
    for op in never_ops() {
        n += 1;
        f.add_raw(n, json!({"op": op, "n": n}), false);
        ran.push(n);
        admit(&ex).await;
    }
    for m in &refused {
        let r = f.finished(*m).unwrap_or_else(|| panic!("{m} not finished"));
        assert_eq!(r["code"], "not_confirmed", "{m}: {r}");
        assert_eq!(r["reason"], "not_confirmed", "{m}: {r}");
    }
    let started: BTreeSet<i64> = f.started().into_iter().collect();
    assert_eq!(started, ran.iter().copied().collect(), "only these ran");
    for m in &ran {
        assert_eq!(f.finished(*m).unwrap()["ok"], true, "{m}");
    }
    assert_eq!(f.marks(), (BTreeSet::new(), None));
}

/// A confirmed op that waited more than 5 minutes in the queue is
/// `lapsed`, not run; one that waited less runs.
#[tokio::test(start_paused = true)]
async fn the_executor_lapses_a_confirmed_op_after_five_minutes() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add_raw(
        1,
        json!({"op": "grant.issue", "peer": "A", "n": 1, "confirmed": true}),
        false,
    );
    f.add_raw(
        2,
        json!({"op": "sharing.resume", "n": 2, "confirmed": true}),
        false,
    );
    f.add_raw(
        3,
        json!({"op": "grant.issue", "peer": "B", "n": 3, "confirmed": true}),
        false,
    );
    {
        let mut rows = f.rows.lock().unwrap();
        rows.get_mut(&1).unwrap().created_ms = now_ms() - CONFIRMED_MAX_AGE_MS - 1;
        rows.get_mut(&2).unwrap().created_ms = now_ms() - CONFIRMED_MAX_AGE_MS - 1;
        rows.get_mut(&3).unwrap().created_ms = now_ms() - CONFIRMED_MAX_AGE_MS + 60_000;
    }
    admit(&ex).await;
    for n in [1, 2] {
        let r = f.finished(n).unwrap();
        assert_eq!(r["code"], "lapsed", "{n}: {r}");
    }
    assert_eq!(f.started(), vec![3], "the lapsed ones never ran");
    assert_eq!(f.finished(3).unwrap()["ok"], true);
}

/// The confirmation is judged before the lapse: an old dialog op without
/// the yes is `not_confirmed` whatever its age (an old tool learns why),
/// one with it is `lapsed`, and a never op still lapses by its own rule.
#[tokio::test(start_paused = true)]
async fn not_confirmed_is_judged_before_the_lapse() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    let old = now_ms() - CONFIRMED_MAX_AGE_MS - 3_600_000;
    f.add_raw(1, json!({"op": "relay.erase", "n": 1}), false);
    f.add_raw(
        2,
        json!({"op": "relay.erase", "n": 2, "confirmed": true}),
        false,
    );
    f.add_raw(
        3,
        json!({"op": "peer.remove", "peer": "A", "n": 3, "confirmed": "true"}),
        false,
    );
    f.add_raw(
        4,
        json!({"op": "reverify.start", "peer": "B", "n": 4}),
        false,
    );
    for n in 1..=4 {
        f.rows.lock().unwrap().get_mut(&n).unwrap().created_ms = old;
    }
    admit(&ex).await;
    for (n, code) in [
        (1, "not_confirmed"),
        (2, "lapsed"),
        (3, "not_confirmed"),
        (4, "lapsed"),
    ] {
        let r = f.finished(n).unwrap();
        assert_eq!(r["code"], code, "{n}: {r}");
    }
    assert_eq!(f.started(), Vec::<i64>::new(), "none ran");
}

/// The clock the lapse test moves (only that test reads it).
static SKEW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn skewed() -> i64 {
    now_ms() + SKEW.load(std::sync::atomic::Ordering::SeqCst)
}

/// The lapse is judged when the command STARTS: an unpairing that waited
/// behind its peer's held command lapses without running.
#[tokio::test(start_paused = true)]
async fn the_lapse_is_judged_when_a_command_starts() {
    let f = Fake::new();
    let limits = Limits {
        clock: Arc::new(skewed),
        ..Limits::default()
    };
    let (ex, _) = start_with(&f, limits, Arc::new(Claims::default()));
    f.add_body(1, json!({"op": "grant.issue", "peer": "A", "n": 1}), true);
    f.add_body(2, json!({"op": "peer.remove", "peer": "A", "n": 2}), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    // While it waits, its age passes.
    SKEW.store(
        crate::daemon::peers::UNPAIR_MAX_AGE_MS + 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    f.release(1);
    settle().await;
    SKEW.store(0, std::sync::atomic::Ordering::SeqCst);
    let r = f.finished(2).unwrap();
    assert_eq!(r["code"], "lapsed");
    assert_eq!(r["reason"], "lapsed", "old readers see `reason`");
    assert_eq!(f.started(), vec![1], "it never ran");
}

/// A deferred command frees its worker and its key at once, stays running
/// (mark, counters, unfinished row) until its job fills the channel, then
/// finishes with that result.
#[tokio::test(start_paused = true)]
async fn a_deferred_result_keeps_the_ticket_open_until_it_resolves() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add_body(
        1,
        json!({"op": "grant.issue", "peer": "A", "n": 1, "defer": true}),
        false,
    );
    f.add(2, "grant.issue", Some("A"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 2], "A's key is free: the next one ran");
    assert!(f.finished(2).is_some());
    assert!(
        f.unfinished(1) && f.finished(1).is_none(),
        "row 1 is not finished"
    );
    assert_eq!(
        f.marks(),
        ([1].into(), Some(1)),
        "still running for the CLI"
    );
    assert_eq!(ex.counters().slow, 1);
    assert_eq!(claims.len(), 1);
    // The job ends.
    f.senders
        .lock()
        .unwrap()
        .remove(&1)
        .unwrap()
        .send(json!({"ok": true, "job": "done"}))
        .unwrap();
    settle().await;
    assert_eq!(f.finished(1).unwrap()["job"], "done");
    assert_eq!(f.marks(), (BTreeSet::new(), None));
    assert!(claims.is_empty());
    assert_eq!(ex.counters().slow, 0);
}

/// A job that ends without an answer finishes the row with a failure.
#[tokio::test(start_paused = true)]
async fn a_deferred_command_whose_job_vanishes_fails() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add_body(
        1,
        json!({"op": "grant.issue", "peer": "A", "n": 1, "defer": true}),
        false,
    );
    admit(&ex).await;
    drop(f.senders.lock().unwrap().remove(&1).unwrap());
    settle().await;
    let r = f.finished(1).unwrap();
    assert_eq!(r["ok"], false);
    assert_eq!(r["code"], "command_failed", "{r}");
    assert_eq!(r["reason"], "command_failed", "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("outcome"),
        "it says the outcome is not known: {r}"
    );
    assert_eq!(f.marks(), (BTreeSet::new(), None));
    assert!(claims.is_empty());
}

/// A panic in the sink while a deferred command's result is written does
/// not leave the ticket open for good.
#[tokio::test(start_paused = true)]
async fn a_panic_writing_a_deferred_result_still_closes_the_ticket() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add_body(
        1,
        json!({"op": "grant.issue", "peer": "A", "n": 1, "defer": true}),
        false,
    );
    admit(&ex).await;
    f.panic_finish.lock().unwrap().insert(1);
    f.senders
        .lock()
        .unwrap()
        .remove(&1)
        .unwrap()
        .send(json!({"ok": true}))
        .unwrap();
    settle().await;
    assert_eq!(f.marks(), (BTreeSet::new(), None), "the mark is gone");
    assert!(claims.is_empty(), "the claim is gone");
    assert_eq!(ex.counters().slow, 0);
}

/// A row held is not run twice: not by a second admit, not by a second
/// executor that shares the claims (a restarted command loop).
#[tokio::test(start_paused = true)]
async fn a_claimed_row_is_never_run_twice() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    admit(&ex).await;
    admit(&ex).await;
    let (second, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    admit(&second).await;
    assert_eq!(f.runs.lock().unwrap()[&1], 1);
    f.release(1);
    settle().await;
    assert_eq!(f.runs.lock().unwrap()[&1], 1);
    assert!(claims.is_empty());
}

/// A worker dropped mid-command (a kill, a dead worker) frees its key, its
/// mark and its claim without finishing the row: a new executor runs it.
#[tokio::test(start_paused = true)]
async fn a_dropped_worker_frees_its_ticket_and_the_row_runs_again() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    assert_eq!(ex.health().workers_down, 0);
    ex.abort_workers();
    settle().await;
    assert_eq!(ex.health().workers_down, 3);
    assert!(f.unfinished(1) && f.finished(1).is_none());
    assert_eq!(f.marks(), (BTreeSet::new(), None));
    assert!(claims.is_empty(), "the claim is free");
    let (again, _) = start_with(&f, Limits::default(), Arc::clone(&claims));
    f.gates
        .lock()
        .unwrap()
        .insert(1, Arc::new(Semaphore::new(1)));
    admit(&again).await;
    assert!(f.finished(1).is_some(), "the new executor ran the row");
    assert_eq!(f.runs.lock().unwrap()[&1], 2);
}

/// Shutdown starts nothing queued (rows stay unfinished, claims freed), waits
/// for the running command and aborts nothing.
#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_the_running_and_leaves_the_queued_durable() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    let ex = Arc::new(ex);
    f.add(1, "grant.issue", Some("A"), true);
    f.add(2, "grant.issue", Some("A"), false);
    f.add(3, "grant.issue", Some("B"), true);
    f.add(4, "grant.issue", Some("C"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1, 3]);
    let down = tokio::spawn({
        let ex = Arc::clone(&ex);
        async move { ex.shutdown(Duration::from_secs(60)).await }
    });
    settle().await;
    assert!(!down.is_finished(), "waits for the two running");
    assert_eq!(claims.len(), 2, "the queued rows are released");
    f.release(1);
    settle().await;
    assert!(!down.is_finished());
    f.release(3);
    let report = down.await.unwrap();
    assert_eq!((report.still_running, report.left_queued), (0, 2));
    assert!(
        f.finished(1).is_some() && f.finished(3).is_some(),
        "ran to the end"
    );
    assert!(
        f.unfinished(2) && f.unfinished(4),
        "queued rows stay durable"
    );
    assert_eq!(f.started(), vec![1, 3], "nothing queued started");
    ex.admit();
    settle().await;
    assert_eq!(f.started(), vec![1, 3], "a stopped executor admits nothing");
}

/// Past the grace a command still running is reported and not aborted: it
/// finishes when its gate opens.
#[tokio::test(start_paused = true)]
async fn shutdown_past_its_grace_aborts_nothing() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    admit(&ex).await;
    let report = ex.shutdown(Duration::from_secs(1)).await;
    assert_eq!((report.still_running, report.left_queued), (1, 0));
    f.release(1);
    settle().await;
    assert!(
        f.finished(1).is_some_and(|r| r["ok"] == true),
        "not aborted"
    );
}

/// The numbers for the health value: waiting and running per lane, and how
/// long the oldest waiting command has waited.
#[tokio::test(start_paused = true)]
async fn counters_show_the_queue_and_the_oldest_wait() {
    let f = Fake::new();
    let (ex, _) = start(&f);
    assert_eq!(ex.counters(), Counters::default());
    for n in 1..=4 {
        f.add(n, "grant.issue", Some(&format!("P{n}")), true);
    }
    f.add(5, "starter.status", None, true);
    f.add(6, "starter.events", None, true);
    admit(&ex).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let c = ex.counters();
    assert_eq!((c.urgent, c.slow), (2, 4), "{c:?}");
    assert!(
        (5_000..6_000).contains(&c.oldest_wait_ms),
        "oldest waited {} ms",
        c.oldest_wait_ms
    );
    for n in 1..=6 {
        f.release(n);
        settle().await;
    }
    assert_eq!(ex.counters(), Counters::default());
}

// ---------- 4b: safety commands in the urgent lane, hooks, supersede ----------

/// A safety command in the urgent lane is not refused for a full urgent
/// queue either: the revoke, stop and pause that run urgent since 4b are
/// exempt from the 64, as the slow ones were from the 32.
#[tokio::test(start_paused = true)]
async fn a_safety_command_is_not_refused_when_the_urgent_queue_is_full() {
    let f = Fake::new();
    let limits = Limits {
        urgent_queue: 1,
        ..Limits::default()
    };
    let (ex, claims) = start_with(&f, limits, Arc::new(Claims::default()));
    f.add(1, "starter.status", None, true);
    admit(&ex).await;
    f.add(2, "starter.status", None, true);
    f.add(3, "starter.status", None, false);
    f.add(4, "grant.revoke", Some("X"), false);
    f.add(5, "task.stop", None, false);
    f.add(6, "sharing.pause", None, false);
    admit(&ex).await;
    assert_eq!(f.finished(3).unwrap()["code"], "queue_full");
    for n in [4, 5, 6] {
        assert!(f.finished(n).is_none() && f.unfinished(n), "{n} is queued");
    }
    assert_eq!(claims.len(), 5, "1 runs, 2 waits, 4 5 6 wait; 3 is refused");
    f.release(1);
    settle().await;
    f.release(2);
    settle().await;
    for n in [4, 5, 6] {
        assert!(f.finished(n).is_some_and(|r| r["ok"] == true), "{n} ran");
    }
    assert!(claims.is_empty());
}

/// The urgent lane's safety commands have the memory backstop too.
#[tokio::test(start_paused = true)]
async fn the_urgent_safety_backstop_still_bounds_memory() {
    let f = Fake::new();
    let limits = Limits {
        urgent_queue: 1,
        safety_backstop: 2,
        ..Limits::default()
    };
    let (ex, _) = start_with(&f, limits, Arc::new(Claims::default()));
    f.add(1, "grant.revoke", Some("R1"), true);
    admit(&ex).await;
    for n in 2..=6 {
        f.add(n, "grant.revoke", Some(&format!("R{n}")), true);
    }
    admit(&ex).await;
    let refused = (2..=6)
        .filter(|n| f.finished(*n).is_some_and(|r| r["code"] == "queue_full"))
        .count();
    assert_eq!(refused, 3, "two queued, the rest past the backstop");
}

/// The handler hears of a command when it is queued (with its lane), not
/// when it is refused, and when its ticket ends, however it ends.
#[tokio::test(start_paused = true)]
async fn the_handler_hears_when_a_command_is_queued_and_when_it_ends() {
    let f = Fake::new();
    let limits = Limits {
        slow_queue: 1,
        ..Limits::default()
    };
    let (ex, _) = start_with(&f, limits, Arc::new(Claims::default()));
    f.add(1, "grant.issue", Some("A"), true);
    admit(&ex).await;
    f.add(2, "grant.issue", Some("B"), true);
    admit(&ex).await;
    f.add(3, "grant.issue", Some("C"), false);
    f.add(4, "grant.issue", Some("D"), false);
    f.add(5, "starter.status", None, false);
    admit(&ex).await;
    let queued = f.queued_log.lock().unwrap().clone();
    assert!(queued.contains(&(1, CommandLane::Slow)));
    assert!(queued.contains(&(3, CommandLane::Slow)));
    assert!(queued.contains(&(5, CommandLane::Urgent)));
    assert!(
        !queued.iter().any(|(n, _)| *n == 4),
        "4 was refused queue_full: never queued"
    );
    assert!(f.ended_log.lock().unwrap().contains(&5), "5 ran and ended");
    assert!(!f.ended_log.lock().unwrap().contains(&1), "1 still runs");
    f.release(1);
    f.release(2);
    settle().await;
    let mut ended = f.ended_log.lock().unwrap().clone();
    ended.sort_unstable();
    assert_eq!(ended, vec![1, 2, 3, 5]);
}

/// A command that was finished while it waited (a revoke of its peer
/// superseded it) is not run and its row is not written again; its key,
/// its mark and its claim are freed.
#[tokio::test(start_paused = true)]
async fn a_command_finished_while_it_waited_is_not_run() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    f.add(2, "grant.issue", Some("A"), false);
    admit(&ex).await;
    assert_eq!(f.started(), vec![1]);
    // Someone else finished row 2 durably.
    f.rows.lock().unwrap().remove(&2);
    f.release(1);
    settle().await;
    assert_eq!(f.started(), vec![1], "2 never started");
    assert!(
        f.finished(2).is_none(),
        "2's row is not written by the worker"
    );
    assert!(claims.is_empty());
    assert_eq!(f.marks(), (BTreeSet::new(), None));
    assert!(f.ended_log.lock().unwrap().contains(&2));
    // Its key is free again.
    f.add(3, "grant.issue", Some("A"), false);
    admit(&ex).await;
    assert!(f.finished(3).is_some());
}

/// The supersede step sees which commands have started (running, or
/// deferred and not answered) and which have not.
#[tokio::test(start_paused = true)]
async fn the_supersede_step_sees_started_and_unstarted_commands() {
    let f = Fake::new();
    let (ex, claims) = start(&f);
    f.add(1, "grant.issue", Some("A"), true);
    f.add_body(
        2,
        json!({"op": "grant.issue", "peer": "B", "n": 2, "defer": true}),
        false,
    );
    f.add(3, "grant.issue", Some("A"), false);
    admit(&ex).await;
    let seen = claims.while_none_start(|started| (started(1), started(2), started(3)));
    assert_eq!(seen, (true, true, false));
}

/// While the supersede step runs, no command starts and nothing is claimed:
/// it holds the lock a worker needs, so a command it finds unstarted is
/// still unstarted when it writes the row.
#[test]
fn no_command_starts_while_the_supersede_step_runs() {
    let claims = Arc::new(Claims::default());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t = claims.while_none_start(|_| {
        let (c, d) = (Arc::clone(&claims), Arc::clone(&done));
        let t = std::thread::spawn(move || {
            let _ = c.claim(7);
            d.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        // A negative assertion: a short real wait is all it can be.
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !done.load(std::sync::atomic::Ordering::SeqCst),
            "a claim got through while the step held the lock"
        );
        t
    });
    t.join().unwrap();
    assert!(done.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(claims.len(), 1);
}
