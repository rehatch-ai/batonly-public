//! The command executor (#289 PR 4a): how the daemon runs the CLI's queued
//! commands (and, later, #387's control API) now that one slow command must
//! not hold up a short one.
//!
//! # Shape
//!
//! The durable `commands` table is the queue and the file poller is the only
//! [`CommandSource`] for now; a [`ResultSink`] writes a command's result and
//! its "running" marks. The executor is generic over a [`CommandHandler`]
//! (what a command does), so it is built and tested alone, like the inbox's
//! lane executor (`lanes.rs`).
//!
//! * [`lane_of_op`] puts every op in a lane. **Urgent** commands (reads, and
//!   the few writes that only lower exposure or finish at once) run on ONE
//!   urgent worker. Everything else, and every op the table does not know, is
//!   **slow** and runs on [`Limits::slow_workers`] (two) slow workers.
//! * **Per-peer order among slow commands.** A slow command naming a peer
//!   starts only after every earlier slow command naming that peer has
//!   returned from its worker. A slow command that names no peer takes the
//!   one `global` key instead, so two of them (two erases, two setups) never
//!   run together. Commands of different keys run side by side.
//! * **Lanes keep the order inside a family.** Ops of one family
//!   ([`family_of`]: `sharing.`, `peer.own.`, `starter.`) never overtake each
//!   other across lanes, in either direction: an urgent command waits for an
//!   earlier slow command of its family to end, and a slow command waits for
//!   an earlier urgent one. So `sharing.pause` then `sharing.resume` ends
//!   resumed and `sharing.resume` then `sharing.pause` ends paused, as in the
//!   serial loop. Revoke, stop and unpair have no family, so the rule never
//!   holds them. One live cost: `starter.pause` (urgent) waits for an earlier
//!   queued `starter.reset`/`resume`/`set_budget`/`reset_day`, which can in
//!   turn wait on the global key behind a stuck erase; no worse than the
//!   serial loop.
//! * **One urgent worker, so urgent means store-only.** A stuck urgent
//!   command starves every other urgent one. Ops that await a runtime or an
//!   own-device lock (`peer.own.clear`) are slow.
//! * **Bounds.** At most [`Limits::slow_queue`] slow and [`Limits::urgent_queue`]
//!   urgent commands wait (not started); a command that does not fit is
//!   finished at once with `code: "queue_full"`, so the CLI hears a refusal
//!   and no row is stuck. Safety commands ([`is_safety_op`]: revoke, stop,
//!   pause, unpair) are exempt from the slow bound (only a memory backstop,
//!   [`Limits::safety_backstop`], applies): the old loop never refused them.
//! * **Deferred results.** A handler returns [`Run::Done`] or
//!   [`Run::Deferred`]. A deferred command frees its worker and its key at
//!   once; its ticket stays open (it counts as running, its marks stay, its
//!   row stays unfinished) until the handler's oneshot is filled. A dropped
//!   sender finishes the row with an "outcome unknown" result (the job may
//!   have done its work). **A deferred job escapes the per-peer order:** the
//!   key is free as soon as the worker returns, so 4b and 5a must not lean on
//!   the key for issue-versus-revoke of a deferred revoke; their own guard
//!   (the epoch, the check inside `put_grant`) has to.
//! * **Claims.** What must hold across a restart of the command loop lives in
//!   [`Claims`], which outlives an executor: the rows held (a row is never
//!   run twice), the busy per-peer keys and the open tickets (so per-peer
//!   order and the family rules hold between a new executor and the commands
//!   its predecessor still runs), and the wake-up.
//!
//! # Guarantees, each tested
//!
//! * the age-lapse checks ([`lapse_reason`]) run when a command starts, so a
//!   command that waited for its peer's order is judged by its whole wait;
//! * an op that is not in [`CONFIRM_POLICY`], and a command with no op, is
//!   refused `unknown_command` before any handler runs (fail closed);
//! * a [`Confirm::Dialog`] op ([`CONFIRM_POLICY`]) without `confirmed: true`
//!   is refused `not_confirmed` before its handler runs, whichever source
//!   queued it and whatever its age (checked before the lapse), and one
//!   with it lapses after [`CONFIRMED_MAX_AGE_MS`];
//! * a panic in a command fails that command (a result, no ticket left) and
//!   the worker goes on;
//! * a worker that is dropped mid-command (a test hook, `Daemon::kill`)
//!   releases its key, its mark and its claim without finishing the row, so
//!   the row is read again, as after a crash;
//! * shutdown starts no queued command, leaves their rows durable, waits up
//!   to a grace for the running ones and aborts nothing.
//!
//! # Commit and job (4b)
//!
//! `grant.revoke`, `task.stop` and `sharing.pause` are urgent: the handler
//! does only their commit (`grant.revoke` and `sharing.pause` under the
//! admission lock; `task.stop` takes only its stop claim and marks the task;
//! none awaits a runtime, a network or `grant_ops`) and returns
//! [`Run::Deferred`]; the durable job
//! that does the stopping writes the result when it ends. Such a command is
//! a safety command: never refused for load in either lane.
//!
//! **`superseded`.** A revoke finishes every earlier unfinished slow
//! command naming its peer, durably, with `code: "superseded"`, inside
//! [`Claims::while_none_start`]: a command that has started is left alone
//! (5a closes that case inside `put_grant`), and one that starts after finds
//! its row finished ([`CommandSource::is_pending`]) and does not run. The
//! epoch the daemon bumps at the same step is the second check; a baseline
//! stamped at queue time ([`CommandHandler::queued`]) is what 5a compares.
//!
//! [`CODES`] lists the result codes #399 will map.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use batonly_core::types::Timestamp;
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;

use super::wire::CommandRow;
use super::{
    cmd_code, command_refusal, erase, invites_ctl, own_device, pair_invite, peers, reverify,
    starter_ctl,
};

/// `code` of a command refused for want of room.
pub(crate) const CODE_QUEUE_FULL: &str = "queue_full";
/// `code` of a command that waited too long to still be acted on.
pub(crate) const CODE_LAPSED: &str = "lapsed";
/// `code` of a command that must wait for another action on its subject
/// (reserved for #399; nothing returns it yet).
#[allow(dead_code, reason = "listed for #399; the control API uses it")]
pub(crate) const CODE_BUSY: &str = "busy";
/// `code` of a command overtaken by a revoke of its peer (4b): finished
/// durably, never run.
pub(crate) const CODE_SUPERSEDED: &str = "superseded";

/// `code` of a [`Confirm::Dialog`] command without `confirmed: true`.
pub(crate) const CODE_NOT_CONFIRMED: &str = "not_confirmed";
/// `code` of a grant issue refused because the stored revision is not older
/// than the one issued (5a).
pub(crate) const CODE_STALE_REVISION: &str = "stale_revision";

/// The result codes of commands, for #399.
#[allow(dead_code, reason = "handed to #399")]
pub(crate) const CODES: &[&str] = &[
    CODE_BUSY,
    CODE_QUEUE_FULL,
    CODE_SUPERSEDED,
    CODE_STALE_REVISION,
    CODE_LAPSED,
    CODE_NOT_CONFIRMED,
];

/// The result of a command whose handler panicked.
const FAILED: &str = "the connector failed while running this command";

/// The result of a deferred command whose job ended without an answer: the
/// job may well have done its work.
const UNKNOWN: &str = "the outcome of this command is not known: its job ended without an answer; check the connector's state before running it again";

/// Which worker takes a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandLane {
    /// Short, store-only work: reads and writes that only lower exposure.
    Urgent,
    /// Everything that waits on a runtime, a network call or a lock.
    Slow,
}

/// What the table says about an op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Urgent,
    Slow,
    /// Returns at its commit (4b: `grant.revoke`, `task.stop`,
    /// `sharing.pause`): urgent, and a safety command (never refused for
    /// load). The work after the commit is a durable job that answers later
    /// ([`Run::Deferred`]).
    Commit,
    /// A safety command that does not return at its commit yet: slow until
    /// it does (5b for `peer.remove`), never refused for load.
    CommitLater,
}

/// Every op the daemon's `command` match handles, and its lane. An op that
/// is not here is slow (`lane_of_op`); `every_handled_op_has_a_row` fails
/// when an op constant or a literal of the match has no row.
const TABLE: &[(&str, Row)] = &[
    // Grants and tasks.
    ("grant.issue", Row::Slow),
    ("grant.revoke", Row::Commit),
    ("task.approve", Row::Slow),
    ("task.deny", Row::Slow),
    ("task.stop", Row::Commit),
    // Box tasks: start runs a registered runner (deferred in the handler so
    // the worker is free); stop/cancel/kill only lower exposure (safety);
    // history and usage are reads.
    ("box.task.cancel", Row::Commit),
    ("box.task.history", Row::Urgent),
    ("box.task.kill", Row::Commit),
    ("box.task.start", Row::Slow),
    ("box.task.stop", Row::Commit),
    ("box.task.usage", Row::Urgent),
    // Sharing.
    ("sharing.pause", Row::Commit),
    ("sharing.resume", Row::Urgent),
    // G4a: a polite stop of the whole connector (as SIGTERM); a safety op,
    // never refused for load.
    ("connector.stop", Row::Commit),
    // G4b: the sharer's pairing. The invite connects to the relay (slow);
    // an answer only hands over to the session; a cancel only withdraws.
    ("pair.invite", Row::Slow),
    ("pair.decide", Row::Urgent),
    ("pair.cancel", Row::Commit),
    // C12: invite links. Making one waits on the relay (slow); stopping
    // only ends links, a store-only safety op never refused for load; the
    // name is a small file write.
    ("invite.make", Row::Slow),
    ("invite.stop", Row::Commit),
    ("invite.name", Row::Slow),
    // C15: the six-word switch, a small file write. On only narrows (it
    // stops every link, store-only, as `invite.stop`): a safety op never
    // refused for load.
    ("invite.six_words", Row::Slow),
    ("invite.six_words_on", Row::Commit),
    ("invite.six_words_off", Row::Slow),
    // The CLI's own housekeeping.
    ("inbox.clear_set_aside", Row::Slow),
    // C49: closing a notice is a store-only delete; the typed name a
    // small store write.
    ("notice.close", Row::Urgent),
    // C17: "Check again" only moves a waiting request's next try up.
    ("notice.check_again", Row::Slow),
    // Peers.
    ("peer.remove", Row::CommitLater),
    // C52: "Remove everyone's access": every link, then every friend, as
    // `peer.remove` does for one (a safety command, slow until it returns
    // at its commit).
    ("sharing.remove_all", Row::CommitLater),
    ("peer.confirm", Row::Slow),
    ("peer.name", Row::Slow),
    ("peer.own.set", Row::Slow),
    // Slow: it awaits a runtime stop and the own-device lock, and one
    // urgent worker must never wait on those.
    ("peer.own.clear", Row::Slow),
    ("reverify.start", Row::Slow),
    ("reverify.respond", Row::Slow),
    ("reverify.decide", Row::Slow),
    ("reverify.cancel", Row::Slow),
    // The relay.
    ("relay.erase.preview", Row::Urgent),
    ("relay.erase", Row::Slow),
    // Copies.
    ("instance.list", Row::Urgent),
    ("instance.export", Row::Slow),
    ("instance.reset", Row::Slow),
    ("instance.retry", Row::Slow),
    ("instance.purge", Row::Slow),
    // Starter tasks.
    ("starter.status", Row::Urgent),
    ("starter.events", Row::Urgent),
    ("starter.pause", Row::Urgent),
    ("starter.resume", Row::Slow),
    ("starter.reset", Row::Slow),
    ("starter.reset_day", Row::Slow),
    ("starter.set_budget", Row::Slow),
    // B's connector.toml (#387 PR H2): file writes, never the urgent lane.
    ("config.update", Row::Slow),
    ("config.undo", Row::Slow),
    // What the agent offers (C19): file reads and writes off the async
    // threads, never the urgent lane.
    ("skill.list", Row::Slow),
    ("skill.switch_on", Row::Slow),
    ("skill.switch_off", Row::Slow),
    ("sharing.something_else_on", Row::Slow),
    ("sharing.something_else_off", Row::Slow),
    // Lookups (C27): `connector.toml` written off the async threads.
    ("sharing.lookups_on", Row::Slow),
    ("sharing.lookups_off", Row::Slow),
    // A card's file switch (C25) and its sentence (C20): file writes.
    ("card.files_off", Row::Slow),
    ("card.files_on", Row::Slow),
    ("card.sentence_set", Row::Slow),
    // "Ask me before each task" (C23).
    ("sharing.ask_on", Row::Slow),
    ("sharing.ask_off", Row::Slow),
    // B's own device key change. Slow: begin and discard wait on the
    // relay and on locks.
    ("identity.rotate", Row::Slow),
    ("identity.rotation", Row::Urgent),
    ("identity.exclude", Row::Slow),
    ("identity.discard", Row::Slow),
    // Tests only (`DaemonOptions::test_commands`).
    ("test.panic", Row::Slow),
    ("test.hold", Row::Slow),
];

/// The ops of the table, for the test that every handled op has a row.
#[cfg(test)]
pub(crate) fn table_ops() -> impl Iterator<Item = &'static str> {
    TABLE.iter().map(|(op, _)| *op)
}

/// The lane of an op: the table's, and slow for an op it does not know or a
/// command with no op.
pub(crate) fn lane_of_op(op: Option<&str>) -> CommandLane {
    let row = op.and_then(|op| TABLE.iter().find(|(o, _)| *o == op).map(|(_, r)| *r));
    match row {
        Some(Row::Urgent | Row::Commit) => CommandLane::Urgent,
        Some(Row::CommitLater | Row::Slow) | None => CommandLane::Slow,
    }
}

/// Whether an op makes B safer by ending something (revoke, stop, pause,
/// unpair): the commit rows. Such a command is never refused for load.
pub(crate) fn is_safety_op(op: Option<&str>) -> bool {
    op.is_some_and(|op| {
        TABLE
            .iter()
            .any(|(o, r)| *o == op && matches!(r, Row::Commit | Row::CommitLater))
    })
}

/// Whether an op needs the person's yes (`confirmed: true` in its body)
/// before the executor runs it (#387 PR E2, ui-contract.md § 5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// It raises what B can be charged, widens access, exports, starts
    /// serving, or changes config or trust: refused `not_confirmed`
    /// without `confirmed: true`, and lapses after
    /// [`CONFIRMED_MAX_AGE_MS`] in the queue.
    Dialog,
    /// It only lowers exposure, reads, or ends something: `confirmed` is
    /// ignored.
    Never,
}

/// How long an op that carries `confirmed: true` may wait in the queue
/// before it lapses (ui-contract.md § 5.3): a yes counts for 5 minutes at
/// most. Ops with a shorter limit of their own keep it ([`lapse_reason`]).
pub const CONFIRMED_MAX_AGE_MS: i64 = 300_000;

/// The closed list: every op of [`TABLE`], and nothing else, is `Dialog` or
/// `Never` here. `every_op_has_a_confirm_policy` and
/// `every_confirm_policy_is_an_op` fail for an op added to one and not the
/// other.
pub const CONFIRM_POLICY: &[(&str, Confirm)] = &[
    // Grants and tasks.
    ("grant.issue", Confirm::Dialog),
    ("grant.revoke", Confirm::Never),
    ("task.approve", Confirm::Dialog),
    ("task.deny", Confirm::Never),
    ("task.stop", Confirm::Never),
    // Box tasks: starting may spend B's compute, so it needs a yes; history,
    // usage and stop/cancel/kill only read or end something.
    ("box.task.cancel", Confirm::Never),
    ("box.task.history", Confirm::Never),
    ("box.task.kill", Confirm::Never),
    ("box.task.start", Confirm::Dialog),
    ("box.task.stop", Confirm::Never),
    ("box.task.usage", Confirm::Never),
    // Sharing: resuming undoes a safety stop.
    ("sharing.pause", Confirm::Never),
    ("sharing.resume", Confirm::Dialog),
    // Stopping only lowers exposure.
    ("connector.stop", Confirm::Never),
    // Pairing: an invitation trusts nobody; the answer to the words does.
    // `pair.decide` is Dialog whatever its answer (`reverify.decide` is
    // only for a match: [`confirm_of_body`]).
    ("pair.invite", Confirm::Never),
    ("pair.decide", Confirm::Dialog),
    ("pair.cancel", Confirm::Never),
    // Invite links (C12): a link lets whoever holds it in, so making one
    // widens access; the owner's name is what friends see. Stopping only
    // ends links.
    ("invite.make", Confirm::Dialog),
    ("invite.stop", Confirm::Never),
    ("invite.name", Confirm::Dialog),
    // C15 (N10 § 2.3): the six-word check on narrows who gets in; off
    // widens it again.
    ("invite.six_words", Confirm::Never),
    ("invite.six_words_on", Confirm::Never),
    ("invite.six_words_off", Confirm::Dialog),
    ("inbox.clear_set_aside", Confirm::Never),
    // C49: closing a notice only hides it.
    ("notice.close", Confirm::Never),
    // C17: "Check again" lets nobody in that its link would not.
    ("notice.check_again", Confirm::Never),
    // Peers. `reverify.decide` is Dialog here, for a match, which changes
    // trust; "No, different" (`matched: false`) asks nothing, since it can
    // only keep or start a pause (C49 part 4a, Steerer's ruling:
    // [`confirm_of_body`]).
    ("peer.remove", Confirm::Dialog),
    // C52: it only lowers exposure (N10 § 2.3); the window asks its own
    // question first.
    ("sharing.remove_all", Confirm::Never),
    ("peer.confirm", Confirm::Dialog),
    // C49: the name the owner typed is the only name notices and a
    // person's page show (N15), so it is set from the `sharing` window
    // (N10's "Add name"), as the owner's own name is.
    ("peer.name", Confirm::Never),
    ("peer.own.set", Confirm::Dialog),
    ("peer.own.clear", Confirm::Never),
    ("reverify.start", Confirm::Never),
    ("reverify.respond", Confirm::Never),
    ("reverify.decide", Confirm::Dialog),
    ("reverify.cancel", Confirm::Never),
    // The relay.
    ("relay.erase.preview", Confirm::Never),
    ("relay.erase", Confirm::Dialog),
    // Copies.
    ("instance.list", Confirm::Never),
    ("instance.export", Confirm::Dialog),
    ("instance.reset", Confirm::Dialog),
    ("instance.retry", Confirm::Dialog),
    ("instance.purge", Confirm::Dialog),
    // Starter tasks: the ones that raise what B can be charged.
    ("starter.status", Confirm::Never),
    ("starter.events", Confirm::Never),
    ("starter.pause", Confirm::Never),
    ("starter.resume", Confirm::Dialog),
    ("starter.reset", Confirm::Dialog),
    ("starter.reset_day", Confirm::Dialog),
    ("starter.set_budget", Confirm::Dialog),
    // B's connector.toml (#387 PR H2): a change of config.
    ("config.update", Confirm::Dialog),
    ("config.undo", Confirm::Dialog),
    // C19 (the note's part two, § 2.3): switching on widens what friends
    // get; listing and switching off do not.
    ("skill.list", Confirm::Never),
    ("skill.switch_on", Confirm::Dialog),
    ("skill.switch_off", Confirm::Never),
    ("sharing.something_else_on", Confirm::Dialog),
    ("sharing.something_else_off", Confirm::Never),
    // C27 (the note's part two, § 2.3): lookups on widen what the agent can
    // reach; off only lowers it.
    ("sharing.lookups_on", Confirm::Dialog),
    ("sharing.lookups_off", Confirm::Never),
    // C25 (N22): "Friends can add a file" on lets a friend send a file
    // under that card, so it widens; off only narrows.
    ("card.files_off", Confirm::Never),
    ("card.files_on", Confirm::Dialog),
    // C20: the owner's sentence changes the fixed words every friend's
    // card is built from (`dialog`, from the `sharing` window, N10).
    ("card.sentence_set", Confirm::Dialog),
    // C23 (N10, N24): turning "Ask me before each task" off lets cards
    // start without the owner's press, so it widens; turning it on only
    // narrows.
    ("sharing.ask_on", Confirm::Never),
    ("sharing.ask_off", Confirm::Dialog),
    // B's own device key change: starting one and not waiting for a
    // requester need the person at a terminal; discarding undoes what was
    // only prepared, and the status reads.
    ("identity.rotate", Confirm::Dialog),
    ("identity.rotation", Confirm::Never),
    ("identity.exclude", Confirm::Dialog),
    ("identity.discard", Confirm::Never),
    // Tests only; never accepted on the socket.
    ("test.panic", Confirm::Never),
    ("test.hold", Confirm::Never),
];

/// The policy of `op`, or `None` for an op the table does not know: the
/// executor refuses such a command `unknown_command` before any handler
/// runs ([`confirm_refusal`]).
#[must_use]
pub fn confirm_of(op: &str) -> Option<Confirm> {
    policy_in(CONFIRM_POLICY, op)
}

/// The policy of the command `body`: [`confirm_of`] its op, except that
/// `reverify.decide` answering *not a match* (`matched` is the boolean
/// `false`) is [`Confirm::Never`] (C49, Steerer's ruling on part 4): that
/// answer can only keep a pause or start one, never lift it, so it asks
/// nothing, as `peer.name`. A match lifts a pause (trust grows) and stays
/// [`Confirm::Dialog`], as does a body whose `matched` is missing or not a
/// boolean.
#[must_use]
pub fn confirm_of_body(body: &Value) -> Option<Confirm> {
    policy_of_body(CONFIRM_POLICY, body)
}

/// [`confirm_of_body`] under `policy`.
fn policy_of_body(policy: &[(&str, Confirm)], body: &Value) -> Option<Confirm> {
    let op = body.get("op").and_then(Value::as_str)?;
    let found = policy_in(policy, op)?;
    if op == DECIDE_OP && body.get("matched").and_then(Value::as_bool) == Some(false) {
        return Some(Confirm::Never);
    }
    Some(found)
}

/// The op whose policy depends on its answer ([`confirm_of_body`]).
const DECIDE_OP: &str = "reverify.decide";

/// The policy `policy` gives `op`, matched on the exact op text.
fn policy_in(policy: &[(&str, Confirm)], op: &str) -> Option<Confirm> {
    policy.iter().find(|(o, _)| *o == op).map(|(_, c)| *c)
}

/// Whether `body` carries the person's yes: `confirmed` is the boolean
/// `true` (not the string `"true"`, not `1`).
fn carries_confirmed(body: &Value) -> bool {
    body.get("confirmed").and_then(Value::as_bool) == Some(true)
}

/// `body` with `confirmed: true` added when its op is [`Confirm::Dialog`]
/// and it has no `confirmed` of its own (an explicit `false` stays). For a
/// tool whose own act is the person's yes: a command typed at the CLI, or
/// a call made after the app's own dialog. Every other body is unchanged.
#[must_use]
pub fn with_user_confirmation(body: &Value) -> Value {
    let mut body = body.clone();
    let dialog = confirm_of_body(&body) == Some(Confirm::Dialog);
    if dialog
        && let Some(o) = body.as_object_mut()
        && !o.contains_key("confirmed")
    {
        o.insert("confirmed".to_owned(), Value::Bool(true));
    }
    body
}

/// The refusal of a command that may not run, or `None` when it may.
/// Checked by the executor before the handler, so nothing is changed,
/// whichever source queued it. It fails closed: a command whose op is not
/// in [`CONFIRM_POLICY`] (or that names no op) is refused
/// `unknown_command`, so an op wired into the handler without a policy row
/// never runs, with or without `confirmed: true` (S3-bis, #1407). A
/// [`Confirm::Dialog`] op without `confirmed: true` is refused
/// `not_confirmed`.
///
/// It reads `body["op"]`, the same text the handler is given and
/// dispatches on (the executor passes the body on unchanged): the table,
/// the dispatcher and this refusal see one op.
pub(crate) fn confirm_refusal(body: &Value) -> Option<Value> {
    refusal_under(CONFIRM_POLICY, body)
}

/// [`confirm_refusal`] under `policy` (a test removes a row from it).
fn refusal_under(policy: &[(&str, Confirm)], body: &Value) -> Option<Value> {
    let Some(policy) = policy_of_body(policy, body) else {
        return Some(command_refusal(
            cmd_code::UNKNOWN_COMMAND,
            "unknown command",
            json!({}),
        ));
    };
    (policy == Confirm::Dialog && !carries_confirmed(body)).then(|| {
        command_refusal(
            CODE_NOT_CONFIRMED,
            "this command needs the person's confirmation (`confirmed: true`), so nothing was changed; a `batonly` older than the connector does not send it: update it",
            json!({}),
        )
    })
}

/// The ops that act on one subject share a family: an urgent command of a
/// family does not overtake an earlier slow command of it.
pub(crate) fn family_of(op: Option<&str>) -> Option<&'static str> {
    let op = op?;
    [
        ("sharing.", "sharing"),
        ("peer.own.", "peer.own"),
        ("starter.", "starter"),
        ("identity.", "identity"),
        // A cancel never overtakes the invite it withdraws.
        ("pair.", "pairing"),
    ]
    .iter()
    .find(|(prefix, _)| op.starts_with(prefix))
    .map(|(_, family)| *family)
}

/// What a slow command is ordered by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    /// The peer the body names (its `peer` field, as text).
    Peer(String),
    /// A command that names no peer: ordered against the others like it.
    Global,
}

/// The ordering key of a command body.
pub(crate) fn key_of(body: &Value) -> Key {
    match body.get("peer").and_then(Value::as_str) {
        Some(p) => Key::Peer(p.to_owned()),
        None => Key::Global,
    }
}

/// How long an `instance.list` may wait in the queue before it lapses (B5I-03).
pub(crate) const INSTANCE_LIST_MAX_AGE_MS: i64 = 15_000;

/// Why a command that waited `waited_ms` in the queue is not acted on, or
/// `None`. Moved here unchanged from the old serial loop: a command that is
/// a person's answer at that moment lapses when it waited.
pub(crate) fn lapse_reason(body: &Value, waited_ms: i64) -> Option<&'static str> {
    match body.get("op").and_then(Value::as_str) {
        // A re-verification command is a person's answer at this moment:
        // one that waited in the queue (the connector was stopped or busy)
        // is dropped, not acted on later.
        // So is the confirmation that marks an own device.
        Some(op) if reverify::is_interactive(op) && waited_ms > reverify::COMMAND_MAX_AGE_MS => {
            Some("this re-verification command waited too long in the queue; run it again")
        }
        // An invitation nobody is waiting for any more is not opened.
        Some(pair_invite::OP_INVITE)
            if !(0..=reverify::COMMAND_MAX_AGE_MS).contains(&waited_ms) =>
        {
            Some("this invitation waited too long in the queue; ask for it again")
        }
        // A link nobody waits for any more is not made (C12).
        Some(invites_ctl::OP_MAKE) if !(0..=invites_ctl::MAKE_MAX_AGE_MS).contains(&waited_ms) => {
            Some(
                "this invite link waited too long in the queue, so none was made; ask for it again",
            )
        }
        // A time after now (the clock was set back) is no proof of a fresh
        // confirmation either. An unpairing too: it names the pin shown then.
        Some(peers::OP_UNPAIR) if !(0..=peers::UNPAIR_MAX_AGE_MS).contains(&waited_ms) => Some(
            "this unpairing waited too long in the queue, so nothing was changed; run `batonly pair remove` again",
        ),
        Some(erase::OP_ERASE) if !(0..=erase::ERASE_MAX_AGE_MS).contains(&waited_ms) => Some(
            "this erase waited too long in the queue, so nothing was changed; run `batonly connector relay erase` again",
        ),
        // Starter ops that raise what B can be charged (or move its
        // records) are B's act of that moment; `starter.pause` only lowers
        // exposure, so it may wait.
        Some(op)
            if starter_ctl::is_aged(op) && !(0..=starter_ctl::MAX_AGE_MS).contains(&waited_ms) =>
        {
            Some(
                "this starter command waited too long in the queue, so nothing was changed; run it again",
            )
        }
        // The doctor's read-only look at the copies (`instance list`): one
        // that waited (it was queued as the connector stopped) is dropped,
        // not run at a later start for a doctor that is long gone. The
        // list a person asks for waits at most as long as their command.
        Some("instance.list") if !(0..=INSTANCE_LIST_MAX_AGE_MS).contains(&waited_ms) => {
            Some("this instance list waited too long in the queue; run it again")
        }
        Some(own_device::OP_SET) if !(0..=own_device::SET_MAX_AGE_MS).contains(&waited_ms) => Some(
            "this confirmation waited too long in the queue, so nothing was marked; run `batonly connector own` again",
        ),
        // Every other op that carries the person's yes (ui-contract.md
        // § 5.3): a yes counts for 5 minutes at most, and one dated after
        // now is no proof of a fresh one. The cases above keep their
        // shorter limits.
        Some(_)
            if confirm_of_body(body) == Some(Confirm::Dialog)
                && carries_confirmed(body)
                && !(0..=CONFIRMED_MAX_AGE_MS).contains(&waited_ms) =>
        {
            Some(
                "this command waited more than 5 minutes in the queue since it was confirmed, so nothing was changed; run it again",
            )
        }
        _ => None,
    }
}

/// Where commands come from.
pub(crate) trait CommandSource: Send + Sync + 'static {
    /// Up to `limit` unfinished commands, lowest number first.
    ///
    /// # Errors
    ///
    /// A text for the log; the executor tries again at the next admit.
    fn pending(&self, limit: usize) -> Result<Vec<CommandRow>, String>;

    /// Whether command `n` is still unfinished. A command that was finished
    /// while it waited (`superseded`) is not run and its row is not
    /// written. An error reading it counts as pending.
    fn is_pending(&self, _n: i64) -> bool {
        true
    }
}

/// Where a command's result and "running" marks go.
pub(crate) trait ResultSink: Send + Sync + 'static {
    /// Command `n` started; `oldest` is the lowest number running now
    /// (`n` included).
    fn mark_running(&self, n: i64, oldest: i64);
    /// Command `n` ended; `oldest` is the lowest number still running.
    fn unmark_running(&self, n: i64, oldest: Option<i64>);
    /// Record the result of `n`: the command is finished.
    fn finish(&self, n: i64, result: &Value);
}

/// How a handler's run ended.
pub(crate) enum Run {
    /// The result is known.
    Done(Value),
    /// The result is written when this fills (4b: a revoke's result comes
    /// when its job ends). The worker and the key are free meanwhile.
    #[allow(
        dead_code,
        reason = "4b's revoke job answers through it; built and tested here"
    )]
    Deferred(oneshot::Receiver<Value>),
}

/// What a command does.
pub(crate) trait CommandHandler: Send + Sync + 'static {
    /// Run command `n` with this body.
    fn run(&self, n: i64, body: Value) -> BoxFuture<'static, Run>;

    /// Command `n` was queued (not refused). The daemon stamps the epoch of
    /// the peer a slow command names here, at queue time, not at start.
    fn queued(&self, _n: i64, _lane: CommandLane, _body: &Value) {}

    /// The ticket of command `n` is over (finished, lapsed, skipped,
    /// dropped): whatever [`Self::queued`] kept for it can go.
    fn ended(&self, _n: i64) {}
}

/// What the executors of one daemon hold between them. It outlives an
/// executor (a command loop that restarts starts a new one), so what must
/// hold across a restart lives here: which rows are held, which per-peer
/// keys are busy, which tickets are open, and the wake-up that tells every
/// executor something ended. Lock order: an executor's `state`, then `held`.
#[derive(Default)]
pub(crate) struct Claims {
    held: Mutex<Held>,
    /// Something changed: a command queued, ended, or a key freed.
    changed: Notify,
}

#[derive(Default)]
struct Held {
    /// Rows held: queued, running, or deferred and not answered.
    claimed: BTreeSet<i64>,
    /// Keys of the slow commands whose workers are busy.
    busy: BTreeSet<Key>,
    /// Open tickets: running, or deferred and not answered.
    running: BTreeMap<i64, Live>,
}

impl Claims {
    fn claim(&self, n: i64) -> bool {
        lock(&self.held).claimed.insert(n)
    }

    fn release(&self, n: i64) {
        lock(&self.held).claimed.remove(&n);
    }

    fn len(&self) -> usize {
        lock(&self.held).claimed.len()
    }

    /// Whether nothing is held.
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.held).claimed.is_empty()
    }

    /// Run `f` while no command can start: `f` gets a test for "command `n`
    /// has started (running, or deferred and not answered)". The lock a
    /// worker needs to start a command is held, so a command `f` finds
    /// unstarted is still unstarted when `f` writes its row, and a worker
    /// that starts it after finds the row finished
    /// ([`CommandSource::is_pending`]). `f` must be short and must not
    /// await.
    pub(crate) fn while_none_start<R>(&self, f: impl FnOnce(&dyn Fn(i64) -> bool) -> R) -> R {
        let held = lock(&self.held);
        f(&|n| held.running.contains_key(&n))
    }
}

/// The bounds.
#[derive(Clone)]
pub(crate) struct Limits {
    /// Urgent commands waiting (not started).
    pub urgent_queue: usize,
    /// Slow commands waiting (not started).
    pub slow_queue: usize,
    /// Slow workers.
    pub slow_workers: usize,
    /// Rows read beyond the ones already held, per admit.
    pub read_extra: usize,
    /// Waiting slow commands at which even a safety command (revoke, stop,
    /// pause, unpair) is refused: a backstop for memory, far above
    /// `slow_queue`, which those commands are exempt from.
    pub safety_backstop: usize,
    /// The clock the age-lapse checks read (Unix ms): the daemon's own
    /// clock, so a test that steps it judges a row's age in that time.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            urgent_queue: 64,
            slow_queue: 32,
            slow_workers: 2,
            read_extra: 64,
            safety_backstop: 1024,
            clock: Arc::new(now_ms),
        }
    }
}

/// What the health value shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    /// Urgent commands waiting or running.
    pub urgent: u64,
    /// Slow commands waiting or running.
    pub slow: u64,
    /// How long the oldest waiting command has waited (ms).
    pub oldest_wait_ms: u64,
}

/// What a supervisor needs to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Health {
    /// Workers that ended without a shutdown.
    pub workers_down: usize,
}

/// What [`CommandExecutor::shutdown`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShutdownReport {
    /// Tickets still open at the end of the grace (not aborted).
    pub still_running: usize,
    /// Commands that were queued and not started (left durable).
    pub left_queued: usize,
}

struct Cmd {
    n: i64,
    body: Value,
    created_ms: i64,
    lane: CommandLane,
    key: Key,
    family: Option<&'static str>,
    queued_at: Instant,
}

struct Live {
    lane: CommandLane,
    family: Option<&'static str>,
}

#[derive(Default)]
struct State {
    stopping: bool,
    urgent: VecDeque<Cmd>,
    slow: VecDeque<Cmd>,
}

struct Inner<S, K, H> {
    source: Arc<S>,
    sink: Arc<K>,
    handler: Arc<H>,
    claims: Arc<Claims>,
    limits: Limits,
    rt: tokio::runtime::Handle,
    state: Mutex<State>,
    /// Abort handles of deferred waiters, for `abort_all` only.
    waiters: Mutex<Vec<AbortHandle>>,
}

/// The executor. Dropping it does not stop anything: call
/// [`CommandExecutor::shutdown`].
pub(crate) struct CommandExecutor<S, K, H> {
    inner: Arc<Inner<S, K, H>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn now_ms() -> i64 {
    Timestamp::now().unix_millis()
}

impl<S: CommandSource, K: ResultSink, H: CommandHandler> CommandExecutor<S, K, H> {
    /// Start the urgent worker and the slow workers.
    pub(crate) fn start(
        source: Arc<S>,
        sink: Arc<K>,
        handler: Arc<H>,
        claims: Arc<Claims>,
        limits: Limits,
    ) -> Self {
        let slow_workers = limits.slow_workers;
        let inner = Arc::new(Inner {
            source,
            sink,
            handler,
            claims,
            limits,
            rt: tokio::runtime::Handle::current(),
            state: Mutex::new(State::default()),
            waiters: Mutex::new(Vec::new()),
        });
        let mut workers = vec![tokio::spawn(Arc::clone(&inner).worker(CommandLane::Urgent))];
        for _ in 0..slow_workers {
            workers.push(tokio::spawn(Arc::clone(&inner).worker(CommandLane::Slow)));
        }
        Self {
            inner,
            workers: Mutex::new(workers),
        }
    }

    /// Read the source and queue what is new. Called by the command loop at
    /// each poll.
    pub(crate) fn admit(&self) {
        self.inner.admit();
    }

    /// The numbers the health value shows.
    pub(crate) fn counters(&self) -> Counters {
        let s = lock(&self.inner.state);
        let held = lock(&self.inner.claims.held);
        let running = |lane| held.running.values().filter(|l| l.lane == lane).count();
        let oldest = s
            .urgent
            .iter()
            .chain(s.slow.iter())
            .map(|c| c.queued_at)
            .min();
        Counters {
            urgent: (s.urgent.len() + running(CommandLane::Urgent)) as u64,
            slow: (s.slow.len() + running(CommandLane::Slow)) as u64,
            oldest_wait_ms: oldest.map_or(0, |at| {
                u64::try_from(Instant::now().duration_since(at).as_millis()).unwrap_or(u64::MAX)
            }),
        }
    }

    /// Workers that ended while the executor was not shut down (a panic
    /// outside every guard).
    pub(crate) fn health(&self) -> Health {
        let stopping = lock(&self.inner.state).stopping;
        let down = lock(&self.workers)
            .iter()
            .filter(|w| !stopping && w.is_finished())
            .count();
        Health { workers_down: down }
    }

    /// Abort every worker and deferred waiter at once: a simulated process
    /// death (`Daemon::kill`). Every row stays durable.
    pub(crate) fn abort_all(&self) {
        lock(&self.inner.state).stopping = true;
        self.abort_workers();
        for h in lock(&self.inner.waiters).drain(..) {
            h.abort();
        }
    }

    /// Abort the workers only, so that [`Self::health`] reports them down
    /// (tests of a supervisor).
    pub(crate) fn abort_workers(&self) {
        for w in lock(&self.workers).iter() {
            w.abort();
        }
    }

    /// Stop starting commands, leave the queued ones durable, wait up to
    /// `grace` for the open tickets. Aborts nothing.
    pub(crate) async fn shutdown(&self, grace: Duration) -> ShutdownReport {
        let left_queued = {
            let mut s = lock(&self.inner.state);
            s.stopping = true;
            let st = &mut *s;
            let queued: Vec<i64> = st
                .urgent
                .drain(..)
                .chain(st.slow.drain(..))
                .map(|c| c.n)
                .collect();
            for n in &queued {
                self.inner.claims.release(*n);
            }
            queued.len()
        };
        self.inner.claims.changed.notify_waiters();
        let deadline = Instant::now() + grace;
        let _ = tokio::time::timeout_at(deadline, async {
            loop {
                let notified = self.inner.claims.changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if lock(&self.inner.claims.held).running.is_empty() {
                    return;
                }
                notified.await;
            }
        })
        .await;
        let still_running = lock(&self.inner.claims.held).running.len();
        // The workers return once stopping is set and their command (if
        // any) ended; one still in a command at the end of the grace is
        // detached, never aborted.
        let workers: Vec<JoinHandle<()>> = lock(&self.workers).drain(..).collect();
        for w in workers {
            let _ = tokio::time::timeout_at(deadline, w).await;
        }
        ShutdownReport {
            still_running,
            left_queued,
        }
    }
}

impl<S: CommandSource, K: ResultSink, H: CommandHandler> Inner<S, K, H> {
    fn admit(&self) {
        if lock(&self.state).stopping {
            return;
        }
        let limit = self.claims.len() + self.limits.read_extra;
        let rows = match self.source.pending(limit) {
            Ok(rows) => rows,
            Err(e) => {
                batonly_core::elog!("batonly-connector: reading the command queue: {e}");
                return;
            }
        };
        let mut queued = false;
        for row in rows {
            if !self.claims.claim(row.n) {
                continue;
            }
            let op = row.body.get("op").and_then(Value::as_str);
            let lane = lane_of_op(op);
            let safety = is_safety_op(op);
            let cmd = Cmd {
                n: row.n,
                created_ms: row.created_ms,
                lane,
                key: key_of(&row.body),
                family: family_of(op),
                body: row.body,
                queued_at: Instant::now(),
            };
            let mut s = lock(&self.state);
            // A command that makes B safer (revoke, stop, pause, unpair) is
            // never refused for load, in either lane: the old loop never
            // refused anything. Only the memory backstop applies.
            let (queue, bound) = match lane {
                CommandLane::Urgent if safety => (&mut s.urgent, self.limits.safety_backstop),
                CommandLane::Urgent => (&mut s.urgent, self.limits.urgent_queue),
                CommandLane::Slow if safety => (&mut s.slow, self.limits.safety_backstop),
                CommandLane::Slow => (&mut s.slow, self.limits.slow_queue),
            };
            if queue.len() >= bound {
                drop(s);
                self.refuse(cmd.n);
                continue;
            }
            self.handler.queued(cmd.n, cmd.lane, &cmd.body);
            queue.push_back(cmd);
            queued = true;
        }
        if queued {
            self.claims.changed.notify_waiters();
        }
    }

    /// Finish a command that does not fit, with a result the CLI prints.
    fn refuse(&self, n: i64) {
        let result = command_refusal(
            CODE_QUEUE_FULL,
            "too many commands are waiting for the connector; try again in a moment",
            json!({}),
        );
        self.sink.finish(n, &result);
        self.claims.release(n);
    }

    /// The next command for a worker of `lane`, marked running.
    fn take(&self, s: &mut State, lane: CommandLane) -> Option<Cmd> {
        if s.stopping {
            return None;
        }
        let State { urgent, slow, .. } = s;
        let mut held = lock(&self.claims.held);
        let Held { busy, running, .. } = &mut *held;
        let cmd = match lane {
            CommandLane::Urgent => {
                // Not past an earlier slow command of its own family.
                let blocked = |c: &Cmd| {
                    c.family.is_some_and(|f| {
                        slow.iter().any(|o| o.family == Some(f) && o.n < c.n)
                            || running.iter().any(|(n, l)| {
                                l.lane == CommandLane::Slow && l.family == Some(f) && *n < c.n
                            })
                    })
                };
                let at = urgent.iter().position(|c| !blocked(c))?;
                urgent.remove(at)?
            }
            CommandLane::Slow => {
                // Not while its key is busy, and not past an earlier
                // urgent command of its own family (`sharing.resume` then
                // `sharing.pause` ends paused, as in the serial loop).
                let blocked = |c: &Cmd| {
                    busy.contains(&c.key)
                        || c.family.is_some_and(|f| {
                            urgent.iter().any(|o| o.family == Some(f) && o.n < c.n)
                                || running.iter().any(|(n, l)| {
                                    l.lane == CommandLane::Urgent && l.family == Some(f) && *n < c.n
                                })
                        })
                };
                let at = slow.iter().position(|c| !blocked(c))?;
                let c = slow.remove(at)?;
                busy.insert(c.key.clone());
                c
            }
        };
        running.insert(
            cmd.n,
            Live {
                lane: cmd.lane,
                family: cmd.family,
            },
        );
        let oldest = running.keys().next().copied().unwrap_or(cmd.n);
        self.sink.mark_running(cmd.n, oldest);
        Some(cmd)
    }

    async fn worker(self: Arc<Self>, lane: CommandLane) {
        loop {
            let notified = self.claims.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let cmd = {
                let mut s = lock(&self.state);
                if s.stopping {
                    return;
                }
                self.take(&mut s, lane)
            };
            match cmd {
                Some(cmd) => self.execute(cmd).await,
                None => notified.await,
            }
        }
    }

    async fn execute(self: &Arc<Self>, cmd: Cmd) {
        let mut guard = Ticket {
            inner: Arc::clone(self),
            n: cmd.n,
            key: (cmd.lane == CommandLane::Slow).then(|| cmd.key.clone()),
            armed: true,
        };
        // Finished while it waited (a revoke of its peer superseded it): not
        // run, and the row is not written again.
        if !self.source.is_pending(cmd.n) {
            self.end(cmd.n, guard.key.as_ref());
            guard.armed = false;
            return;
        }
        let waited = (self.limits.clock)().saturating_sub(cmd.created_ms);
        // A trust-changing op without the person's yes is refused first,
        // whatever its age (an old tool's command says `not_confirmed`, not
        // `lapsed`), before the handler, so nothing is changed, from every
        // source. The lapse then judges the ops that may run.
        let run = if let Some(refused) = confirm_refusal(&cmd.body) {
            Run::Done(refused)
        } else if let Some(why) = lapse_reason(&cmd.body, waited) {
            Run::Done(command_refusal(CODE_LAPSED, why, json!({})))
        } else {
            let handler = Arc::clone(&self.handler);
            let body = cmd.body.clone();
            let n = cmd.n;
            // A command that panics fails, with an error result; the worker
            // and the commands after it go on.
            if let Ok(r) = AssertUnwindSafe(async move { handler.run(n, body).await })
                .catch_unwind()
                .await
            {
                r
            } else {
                batonly_core::elog!("batonly-connector: command {} failed (panicked)", cmd.n);
                Run::Done(command_refusal(cmd_code::COMMAND_FAILED, FAILED, json!({})))
            }
        };
        match run {
            Run::Done(result) => {
                self.sink.finish(cmd.n, &result);
                self.end(cmd.n, guard.key.as_ref());
            }
            Run::Deferred(rx) => {
                // The worker and the key are free; the ticket stays open.
                if let Some(k) = guard.key.take() {
                    lock(&self.claims.held).busy.remove(&k);
                    self.claims.changed.notify_waiters();
                }
                let inner = Arc::clone(self);
                let n = cmd.n;
                let job = self.rt.spawn(async move {
                    let result = rx.await.unwrap_or_else(|_| {
                        batonly_core::elog!(
                            "batonly-connector: command {n}: its job ended without a result"
                        );
                        command_refusal(cmd_code::COMMAND_FAILED, UNKNOWN, json!({}))
                    });
                    // A panic in the sink must not leave the ticket open for
                    // good (its claim held, its entry blocking its family).
                    if std::panic::catch_unwind(AssertUnwindSafe(|| {
                        inner.sink.finish(n, &result);
                    }))
                    .is_err()
                    {
                        batonly_core::elog!(
                            "batonly-connector: command {n}: writing its result failed"
                        );
                    }
                    inner.end(n, None);
                });
                let mut w = lock(&self.waiters);
                w.retain(|h| !h.is_finished());
                w.push(job.abort_handle());
            }
        }
        guard.armed = false;
    }

    /// The ticket of `n` is over: free its key, its mark and its claim.
    fn end(&self, n: i64, key: Option<&Key>) {
        {
            let mut held = lock(&self.claims.held);
            if let Some(k) = key {
                held.busy.remove(k);
            }
            held.running.remove(&n);
            let oldest = held.running.keys().next().copied();
            self.sink.unmark_running(n, oldest);
            held.claimed.remove(&n);
        }
        self.handler.ended(n);
        self.claims.changed.notify_waiters();
    }
}

/// Frees a command's key, mark and claim if its worker is dropped before it
/// finished (not the row: it stays durable and is read again).
struct Ticket<S: CommandSource, K: ResultSink, H: CommandHandler> {
    inner: Arc<Inner<S, K, H>>,
    n: i64,
    key: Option<Key>,
    armed: bool,
}

impl<S: CommandSource, K: ResultSink, H: CommandHandler> Drop for Ticket<S, K, H> {
    fn drop(&mut self) {
        if self.armed {
            self.inner.end(self.n, self.key.as_ref());
        }
    }
}

#[cfg(test)]
mod decide_tests;
#[cfg(test)]
mod tests;
