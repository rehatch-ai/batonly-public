//! The connector's durable task store: grants, task checkpoints, task
//! events, the outbound queue and the A-context to runtime-context map, in
//! one SQLite file.
//!
//! **Why SQLite through `rusqlite` (bundled):** the store is small, local
//! and single-writer; `rusqlite` is a thin synchronous wrapper with no
//! async runtime, macro or TLS dependencies (sqlx pulls in far more and
//! wants compile-time query checking or a runtime), and the `bundled`
//! feature builds the same SQLite on every platform, so CI on macOS, Linux
//! and Windows tests the same engine. Calls are short local transactions
//! made directly from async code (see `docs/mvp-decisions.md`).
//!
//! **Crash safety:** WAL journal, `synchronous = FULL`, and every change is
//! one transaction: a task's checkpoint, its event log rows and the outbound
//! payloads that report the change commit together or not at all
//! (task-lifecycle.md § Checkpoint). Schema changes are numbered migrations
//! tracked in `PRAGMA user_version`.
//!
//! **What is never stored:** a Mode 2 key. A [`TaskRecord`] holds only the
//! credential's ID and a key-store reference (usage.md § Mode 2 credential).
//! Likewise a Mode 3 `stream_secret`: a [`TunnelRecord`] names its key-store
//! entry only (mode3.md § 2.2).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use batonly_core::a2a::{Artifact, Message, StreamResponse, TaskState};
use batonly_core::grant::{Caps, Grant, Mode2Format, Mode2Provider};
use batonly_core::types::{DeviceId, Mode, Timestamp, Usd, Uuid7};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::audit::AuditHead;
use crate::blob::BlobRef;
use crate::outbox::{Outbound, OutboxMessage};
use crate::runtime::RuntimeHandle;

mod erase_friend;
pub use erase_friend::FriendErase;
mod last_card;
mod starter;
pub(crate) use starter::end_requester_in as end_starter_requester_in;
pub use starter::{
    FaultClass, Mark, Reconciled, StarterDay, StarterLedger, StarterTask, StarterUnit, UnitState,
};
mod tunnels;
pub use tunnels::{ConnRefused, OfferUpdate, TunnelRecord, TunnelState};

/// How long a finished task, its artifacts and blobs are kept (O17).
pub const RETENTION_S: i64 = 30 * 86_400;

/// How long a `REJECTED` task is kept. Rejections carry no result, and a
/// paired A could otherwise fill the store with them.
pub const REJECTED_RETENTION_S: i64 = 86_400;

/// Migrations, in order. Entry `i` takes the schema from version `i` to
/// `i + 1`. Never edit a released entry; append a new one.
const MIGRATIONS: &[&str] = &[
    r"
CREATE TABLE grants (
    grant_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    doc TEXT NOT NULL
);
CREATE TABLE contexts (
    grant_id TEXT NOT NULL,
    context_id TEXT NOT NULL,
    runtime_context_id TEXT NOT NULL UNIQUE,
    PRIMARY KEY (grant_id, context_id)
);
CREATE TABLE tasks (
    task_id TEXT PRIMARY KEY,
    requester TEXT NOT NULL,
    message_id TEXT NOT NULL,
    grant_id TEXT NOT NULL,
    context_id TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    terminal_at INTEGER,
    record TEXT NOT NULL,
    UNIQUE (requester, message_id)
);
CREATE INDEX tasks_grant_state ON tasks (grant_id, state);
CREATE INDEX tasks_requester ON tasks (requester, created_at);
CREATE INDEX tasks_terminal ON tasks (terminal_at);
CREATE TABLE task_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL REFERENCES tasks (task_id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    event TEXT NOT NULL
);
CREATE INDEX task_events_task ON task_events (task_id, id);
CREATE TABLE outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    task_id TEXT,
    message TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
",
    r"
CREATE TABLE pending_revocations (
    grant_id TEXT PRIMARY KEY,
    reason TEXT NOT NULL
);
",
    tunnels::MIGRATION,
    // Whether a message B did not approve went into a runtime context
    // (`TaskStore::context_mapping`). Contexts from before are taken to
    // have had one.
    r"
ALTER TABLE contexts ADD COLUMN unapproved INTEGER NOT NULL DEFAULT 0;
UPDATE contexts SET unapproved = 1;
",
    // What B is shown of the files of a message waiting for approval
    // (`TaskStore::file_previews`).
    r"
CREATE TABLE IF NOT EXISTS approval_files (
    task_id TEXT NOT NULL REFERENCES tasks (task_id) ON DELETE CASCADE,
    blob_id TEXT NOT NULL,
    preview TEXT NOT NULL,
    PRIMARY KEY (task_id, blob_id)
);
",
    // How far a pending revocation got (`TaskStore::revocation_progress`,
    // audit CN-05), and the stored rows set aside because they no longer
    // parse (`TaskStore::set_aside_grant`, audit CN-10). A revocation
    // pending from before runs its stops again, as it did then.
    r"
ALTER TABLE pending_revocations ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pending_revocations ADD COLUMN audit_failures INTEGER NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS set_aside (
    tbl TEXT NOT NULL,
    row_key TEXT NOT NULL,
    set_aside_at INTEGER NOT NULL,
    doc TEXT NOT NULL
);
",
    // The admission order of tasks (`TaskRecord::admission_seq`, #449),
    // and the ended tasks by runtime context, for the queries a waiting
    // task makes at each tick (`TaskStore::unsettled_ended_tasks`,
    // `TaskStore::runtime_context_left`), so they read only that runtime
    // context's rows. Only rows whose record is JSON: a record that is not
    // (set aside, audit CN-10) must still be stored and ended.
    r"
CREATE TABLE IF NOT EXISTS counters (
    name TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tasks_ended_by_runtime_context
    ON tasks (grant_id, json_extract(record, '$.runtime.context_id'))
    WHERE terminal_at IS NOT NULL AND json_valid(record);
",
    // The last head written to each grant's audit log, the anchor a log
    // reopened after a restart is verified against
    // (`TaskStore::audit_head`, audit CN-08). Logs from before start
    // without one.
    r"
CREATE TABLE IF NOT EXISTS audit_heads (
    grant_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    hash TEXT NOT NULL
);
",
    // Tasks by context, for deleting a context's runtime mapping with its
    // last task (`TaskStore::purge_expired`, audit CN-09); and, once, the
    // mappings whose tasks earlier builds had already purged.
    r"
CREATE INDEX IF NOT EXISTS tasks_grant_context ON tasks (grant_id, context_id);
DELETE FROM contexts WHERE NOT EXISTS (
    SELECT 1 FROM tasks
    WHERE tasks.grant_id = contexts.grant_id AND tasks.context_id = contexts.context_id
);
",
    // A restart of the grant's audit log is planned while its stored head
    // is still the earlier log's (`TaskStore::mark_audit_restart`, audit
    // CN-08); cleared with the head.
    r"
ALTER TABLE audit_heads ADD COLUMN restart_pending INTEGER NOT NULL DEFAULT 0;
",
    // Per-requester instances (#425, instances.md § 2.2, § 2.3): requesters
    // and their devices, instance records, and runtime contexts keyed by
    // instance. The `contexts` table is unchanged until the live path is
    // re-keyed.
    crate::instances::store::MIGRATION,
    // The starter ledger (starter-tasks.md § 3): units, per-pair counts,
    // the daily budget and the refund streak. A one-way door.
    starter::MIGRATION,
    // Which orphan directories the connector itself moved into the
    // quarantine (12c 6a2 B5i): only a recorded entry is ever deleted from
    // it. A one-way door, as every migration: an older build cannot open a
    // store with this.
    crate::instances::store::QUARANTINE_MIGRATION,
    // The grants whose friend's words were erased (C16, #1417): at a
    // removal, at the end of access and at the friend's own `pair.remove`.
    // A one-way door.
    erase_friend::MIGRATION,
];

/// [`TaskStore::unsettled_ended_tasks`]: by grant and runtime context, on
/// the `tasks_ended_by_runtime_context` index (migration 7).
const UNSETTLED_ENDED_SQL: &str = "SELECT task_id, record FROM tasks
    WHERE grant_id = ?1 AND terminal_at IS NOT NULL AND json_valid(record)
      AND json_extract(record, '$.runtime.context_id') = ?2
      AND (json_extract(record, '$.cancel_pending') = 1
           OR json_extract(record, '$.meta.runtime_may_continue') = 1)
      AND json_extract(record, '$.turn_settled') IS NOT 1
    ORDER BY created_at, task_id";

/// [`TaskStore::runtime_context_left`]: as [`UNSETTLED_ENDED_SQL`].
const RUNTIME_CONTEXT_LEFT_SQL: &str = "SELECT 1 FROM tasks
    WHERE grant_id = ?1 AND terminal_at IS NOT NULL AND json_valid(record)
      AND json_extract(record, '$.runtime.context_id') = ?2
      AND (json_extract(record, '$.context_abandoned') = 1
           OR (?3 AND json_extract(record, '$.meta.reason') = 'interrupted'
               AND (json_extract(record, '$.runtime.submit_started') = 1
                    OR json_extract(record, '$.runtime.handle') IS NOT NULL
                    OR json_extract(record, '$.runtime.session_key') IS NOT NULL)))
    LIMIT 1";

/// How far a pending revocation got ([`TaskStore::revocation_progress`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevocationProgress {
    /// Its stops ran and A was told how the grant's tasks ended; what is
    /// left is the audit record and `grant.revoke`.
    pub stopped: bool,
    /// How many times writing its audit record failed.
    pub audit_failures: u32,
}

/// An open task whose stored record does not parse
/// ([`TaskStore::unreadable_open_tasks`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableTask {
    /// The A-facing task ID.
    pub task_id: String,
    /// A's device, if its column holds a device ID.
    pub requester: Option<DeviceId>,
    /// The grant ID column, as stored.
    pub grant_id: String,
    /// A's context ID column.
    pub context_id: String,
    /// The runtime task, if that part of the record still reads.
    pub handle: Option<RuntimeHandle>,
    /// The task's mode, if that part of the record still reads.
    pub mode: Option<Mode>,
    /// A's ledger IDs of the task's Mode 2 keys, as far as the record
    /// still reads: the current key first, then keys a renewal replaced.
    pub credential_ids: Vec<String>,
}

/// What [`TaskStore::update_task_checked`] did.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // returned once, never stored
pub enum Checked {
    /// Written; the task as stored.
    Updated(TaskRecord),
    /// The task is gone, or the update chose not to write.
    Skipped,
    /// The check inside the transaction said no: nothing was written.
    Refused,
}

/// Store errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// SQLite failed.
    #[error("task store: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A stored document did not parse.
    #[error("task store: corrupt record: {0}")]
    Corrupt(String),
    /// The database was written by a newer connector.
    #[error("task store schema version {0} is newer than this connector supports")]
    TooNew(i64),
    /// The database was written by an older connector (a read-only open
    /// never migrates it).
    #[error(
        "task store schema version {0} is older than this build; update or restart the connector (or try again in a moment if the connector is starting)"
    )]
    TooOld(i64),
    /// The store's file opened, but a later statement of its setup still
    /// failed with plain `SQLITE_CANTOPEN` after trying again for a moment
    /// (#1337): most likely its `-wal` or `-shm` file could not be opened,
    /// for a moment (in use) or for good (another account's). Holds the
    /// file's name and its path (the message names the path, for the log and the terminal only), and
    /// the last SQLite error as its source, for logs. Nothing a caller
    /// queues was written.
    #[error("{}", batonly_core::sqlite_open::unopenable_text("task store", .path))]
    Unopenable {
        /// The store's file name.
        file: String,
        /// The store's full path: for the log and the terminal only, never the app's window or a wire message.
        /// Boxed: a `PathBuf` is 32 bytes on Windows and made `DaemonError` 128 bytes there
        /// (`clippy::result_large_err`); a boxed path is 16 on every platform.
        path: Box<std::path::Path>,
        /// The last try's error.
        #[source]
        cause: rusqlite::Error,
    },
    /// A task with this `(requester, messageId)` already exists.
    #[error("duplicate task")]
    Duplicate,
    /// A starter admission the ledger would not allow: no free unit, or no
    /// room in the day's budget. Nothing is written.
    #[error("starter allowance or daily budget exhausted")]
    StarterLimit,
    /// A starter task whose requester has no current device (an unpair won
    /// the race, or the device is not the requester's): admission answers
    /// `starter_unavailable`. Nothing is written.
    #[error("starter requester has no current device")]
    NoCurrentDevice,
    /// A simulated crash ([`TaskStore::crash_after_state`]); tests only.
    #[error("task store: injected crash")]
    Injected,
}

/// Spend and turns used so far, from the Mode 2 proxy (#17, #18).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consumption {
    /// Spend so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_usd: Option<Usd>,
    /// Upstream model requests so far.
    #[serde(default)]
    pub turns: u64,
    /// The latest signed usage record for the task (interim or final; the
    /// highest `seq`), as sent or to be sent to A. Totals carry across a
    /// restart from here (usage.md § Restarts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Value>,
}

impl Consumption {
    /// The `seq` of [`Self::record`], 0 without one.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.record
            .as_ref()
            .and_then(|r| r.get("seq"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    /// Whether [`Self::record`] is the task's final record.
    #[must_use]
    pub fn has_final(&self) -> bool {
        self.record
            .as_ref()
            .and_then(|r| r.get("final"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// Take a signed usage record's totals if it is newer than what is
    /// held. Returns whether it was taken.
    pub fn note(&mut self, record: &Value) -> bool {
        let seq = record.get("seq").and_then(Value::as_u64).unwrap_or(0);
        if self.record.is_some() && seq <= self.seq() {
            return false;
        }
        if let Some(c) = record
            .pointer("/model/cost_usd")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Usd>().ok())
        {
            self.spend_usd = Some(c);
        }
        if let Some(t) = record.get("turns").and_then(Value::as_u64) {
            self.turns = t;
        }
        self.record = Some(record.clone());
        true
    }
}

/// Where the task's Mode 2 key is, and the non-secret facts admission
/// re-checks. The key itself is never stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRef {
    /// A's ledger ID for the key.
    pub credential_id: String,
    /// Provider.
    pub provider: Mode2Provider,
    /// API format.
    pub format: Mode2Format,
    /// When the key expires.
    pub expires_at: Timestamp,
    /// The OS key-store entry the proxy keeps it under, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keystore_ref: Option<String>,
    /// The `credential_id` a `credential.request` was last sent for, so it
    /// is sent once per key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_for: Option<String>,
    /// Earlier keys of the task, replaced by a renewal while a model call
    /// still used them: each is released (`replaced`) once no call uses
    /// it, or with the task's end (#195).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<String>,
}

/// A file from A, by reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// The blob.
    pub blob: BlobRef,
    /// File name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Media type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

/// The runtime side of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeBinding {
    /// Runtime kind.
    pub kind: String,
    /// Runtime version.
    pub version: String,
    /// The connector-minted runtime context.
    pub context_id: String,
    /// The current runtime task, once submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<RuntimeHandle>,
    /// The runtime session key, known before submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// The current message was handed to the adapter; without a handle,
    /// the runtime may or may not have it.
    #[serde(default)]
    pub submit_started: bool,
    /// Owner-only cause, never copied into the task metadata sent to the friend.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub box_probe_failed: bool,
}

impl RuntimeBinding {
    /// Whether the runtime may have the task.
    #[must_use]
    pub fn maybe_submitted(&self) -> bool {
        self.handle.is_some() || self.session_key.is_some() || self.submit_started
    }
}

/// The `CancelTask` request a cancel answers ([`TaskRecord::cancel_answer`]):
/// the JSON-RPC `id` and the envelope the answer replies to. The requester
/// is the task's own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelAnswer {
    /// The request's JSON-RPC `id`, already cut to what an answer echoes.
    pub rpc_id: serde_json::Value,
    /// The envelope the answer replies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

/// A task and its checkpoint (task-lifecycle.md § Checkpoint). `Debug`
/// leaves out A's content and blob keys.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent persisted flags, not a state machine
pub struct TaskRecord {
    /// A-facing task ID.
    pub task_id: String,
    /// A's device.
    pub requester: DeviceId,
    /// A's context.
    pub context_id: String,
    /// `messageId` of A's first message (de-dup key).
    pub message_id: String,
    /// The grant.
    pub grant_id: Uuid7,
    /// The revision admission evaluated.
    pub grant_revision: u64,
    /// Agent.
    pub agent_id: String,
    /// Skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Mode.
    pub mode: Mode,
    /// Effective caps.
    pub caps: Caps,
    /// Use so far.
    #[serde(default)]
    pub consumption: Consumption,
    /// First `WORKING` (wall-clock start), carried across resubmissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// Attempt in a resubmission chain, from 1.
    pub attempt: u32,
    /// The task this resubmits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resubmit_of: Option<String>,
    /// The task that resubmitted this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resubmitted_as: Option<String>,
    /// Current A2A state, as sent to A.
    pub state: TaskState,
    /// Current Batonly task metadata (`Task.metadata[TASK_EXTENSION]`).
    #[serde(default)]
    pub meta: Map<String, Value>,
    /// Current status message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<Message>,
    /// When the current state was entered.
    pub status_at: Timestamp,
    /// Runtime side.
    pub runtime: RuntimeBinding,
    /// A's original message (blob references included) and every later
    /// message from A in this task.
    pub messages: Vec<Message>,
    /// A's files.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Mode 2 key reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRef>,
    /// Output modes A accepts.
    #[serde(default)]
    pub accepted_output_modes: Vec<String>,
    /// `AUTH_REQUIRED` ends with `approval_timeout` at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_deadline: Option<Timestamp>,
    /// The current `AUTH_REQUIRED` came from the runtime, mid-task.
    #[serde(default)]
    pub mid_task_approval: bool,
    /// B approves each of A's messages before the runtime gets it: the
    /// task waited for B's approval at its start, so A's answers to
    /// `INPUT_REQUIRED` wait too ([`Self::answer_approval`]), and it runs
    /// in a runtime context only B-approved messages went into.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approves_input: bool,
    /// The current `AUTH_REQUIRED` waits for B to approve A's latest
    /// message, an answer to `INPUT_REQUIRED`, before the runtime gets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_approval: bool,
    /// The answer waiting for B is in a task that started without B's
    /// approval (its skill became `ask` since): B is shown the task's first
    /// message with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_in_unapproved_task: bool,
    /// The agent's question of the latest `INPUT_REQUIRED`, as the runtime
    /// asked it (sanitised): shown to B with an answer waiting for approval
    /// in a task that started without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_question: Option<Message>,
    /// What the runtime asked B to approve in the current mid-task
    /// `AUTH_REQUIRED` (sanitised), if it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_request: Option<Message>,
    /// The task started in a fresh runtime context because its A context's
    /// held turns its approval could not cover (task-lifecycle.md §
    /// Auth-required): A is told (`context_restarted` in the task's
    /// metadata, for the task's life).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context_restarted: bool,
    /// When the current `INPUT_REQUIRED` began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_since: Option<Timestamp>,
    /// Artifacts seen before the runtime finished.
    #[serde(default)]
    pub partial_artifacts: Vec<Artifact>,
    /// Final artifacts, A-facing (sanitised, large content in blobs).
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    /// Blobs this connector uploaded for the task's results.
    #[serde(default)]
    pub result_blobs: Vec<BlobRef>,
    /// Created.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
    /// Entered a terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_at: Option<Timestamp>,
    /// Moved to `CANCELED` but the runtime cancel and A's notice are not
    /// done yet (finished on restart if the connector died in between).
    #[serde(default)]
    pub cancel_pending: bool,
    /// A's `CancelTask` request this cancel answers, kept with the mark so
    /// that whoever finishes the cancel (the stop job, the tick, a
    /// restart) sends the answer together with the final event, with the
    /// flags (#289). `None` for a cancel nobody asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_answer: Option<CancelAnswer>,
    /// Start attempts that found the runtime unavailable.
    #[serde(default)]
    pub start_failures: u32,
    /// Ended `FAILED` (`interrupted` or `runtime_not_ready`, resubmittable)
    /// and the automatic resubmission decision is not made yet. Set in the
    /// same transaction as the `FAILED`, cleared in the one that makes the
    /// decision, so a connector that dies in between decides once on
    /// restart (task-lifecycle.md § Resubmission).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_resubmit_due: bool,
    /// This attempt was started by the connector itself (automatic
    /// resubmission), not by A.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub connector_resubmission: bool,
    /// An automatic Mode 2 resubmission waiting for its first key from A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_wait: Option<KeyWait>,
    /// Not started before this time (an automatic resubmission of a
    /// `runtime_not_ready` task waits out the warm-up window).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_after: Option<Timestamp>,
    /// Since when the task has waited `SUBMITTED` behind its current
    /// blocker ([`Self::waiting_behind`]) in its runtime context (#449);
    /// cleared when it goes on to start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<Timestamp>,
    /// The task it waits behind (#449): the earliest one that holds it.
    /// When that changes, [`Self::waiting_since`] starts again, so the
    /// safety bound measures one blocker's life.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_behind: Option<String>,
    /// When the task first waited (#449); the whole wait is capped
    /// ([`crate::orchestrator::Config::total_wait_limit`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_first_since: Option<Timestamp>,
    /// The task ended, its turn might still have been running, and the
    /// runtime never confirmed its context idle within the grace: A's
    /// context was moved off its runtime context, so nothing more is sent
    /// there (#449).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context_abandoned: bool,
    /// Order of admission in this store (#449), from 1; the connector's
    /// own resubmission keeps its original's, so it keeps its place among
    /// the tasks of its runtime context. 0: assigned on insert (or a task
    /// from before, which counts as earlier than all others).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub admission_seq: u64,
    /// The task ended, but its runtime turn might not have (a cancel or
    /// stop still running or not seen to work, `runtime_may_continue`), and
    /// the adapter has since seen its runtime context idle (#449): it no
    /// longer holds later tasks there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_settled: bool,
    /// A task that waited and found its Mode 2 key too close to expiry to
    /// start: it asked A for a renewal and ends `key_expired` if none has
    /// come by this time (#449).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_deadline: Option<Timestamp>,
    /// A's untyped `mode3` sidecar block, persisted with the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3: Option<serde_json::Value>,
    /// Present on a starter task (starter-tasks.md): B pays for it. The
    /// ledger is derived from it inside the store's write path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<Box<StarterTask>>,
    /// The last model call upstream did not answer with a result, when the
    /// task ended `FAILED` (#783): B's own record, for the task's detail;
    /// never sent to A, never the reply or a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_failure: Option<UpstreamFailureNote>,
    /// The reply check withheld a reply and the task ended `FAILED`
    /// `reply_withheld` (#846). Set in the same write as the failure, by
    /// the check's wiring; nothing sets it yet, so every task reads false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_withheld: bool,
    /// Audit-only mode (#846): the check would have withheld a reply and
    /// delivered it. The class is the same field as for a real withhold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_would_withhold: bool,
    /// Why, as a class code (`secret`, `verbatim`, `squeezed`,
    /// `fingerprint`, `ledger`, `unavailable`; [`crate::audit::reply_class`]):
    /// never text or offsets. Set with `reply_withheld` or
    /// `reply_would_withhold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_withheld_class: Option<String>,
    /// Phase 2D (C18): on a task to an agent offered as cards, the card ID
    /// (Version 1's task ID; its own on a first pass or "Something else"),
    /// what a change names. Kept by its resubmissions. In A's metadata as
    /// `card_id` (C21).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    /// Phase 2D (C21): which version of its card's piece this task is, from
    /// 1, set with `card_id` at admission: a change admitted when the card's
    /// highest version is n is n + 1. Kept by its resubmissions. In A's
    /// metadata as `version`. A card task stored before C21 has none and
    /// counts as 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Phase 2D (C73): on a card that completed, how many web pages the
    /// lookup tool opened for it, when that is known and at least one. Only
    /// the number: no address, title or page text. In A's metadata as
    /// `web_pages`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_pages: Option<u32>,
}

/// What B keeps of a failed model call: the HTTP status (none when upstream
/// was not reached) and the class, a fixed word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamFailureNote {
    /// The HTTP status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The class.
    pub class: batonly_proxy::upstream::UpstreamErrorClass,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Text shown of all files of one message together, and so of one file,
/// at most this many bytes: as much file text as the runtime takes per
/// message ([`crate::runtime::files::MAX_FILE_TEXT_BYTES`]), so every file
/// the runtime would read is shown whole.
pub const FILE_PREVIEWS_MAX_BYTES: usize = crate::runtime::files::MAX_FILE_TEXT_BYTES;

/// What B is shown of one of A's files while approving the message that
/// carries it: the blob it describes, and its contents, revealed once when
/// they are loaded ([`batonly_core::text::reveal_hidden`]). Kept in the
/// store while the approval waits ([`TaskStore::file_previews`]).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePreview {
    /// The blob's ID.
    pub blob_id: String,
    /// The blob's SHA-256: the runtime gets exactly these bytes, since the
    /// download is checked against it.
    pub sha256: String,
    /// The contents.
    pub contents: PreviewContents,
}

impl std::fmt::Debug for FilePreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match &self.contents {
            PreviewContents::Text {
                truncated: true, ..
            } => "text (truncated)",
            PreviewContents::Text { .. } => "text",
            PreviewContents::Binary { .. } => "binary",
            PreviewContents::Unavailable { .. } => "unavailable",
        };
        f.debug_struct("FilePreview")
            .field("blob_id", &self.blob_id)
            .field("contents", &kind)
            .finish_non_exhaustive()
    }
}

/// A file's contents as B is shown them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewContents {
    /// UTF-8 text, which the adapters put into the model's text, revealed:
    /// all of it, or (`truncated`) its first `shown_bytes` only, which
    /// leaves the approval not ready.
    Text {
        /// The text as shown.
        revealed: batonly_core::text::Revealed,
        /// Bytes of the file in `revealed`.
        shown_bytes: u64,
        /// The file's size.
        total_bytes: u64,
        /// Only the start is shown.
        truncated: bool,
    },
    /// Not UTF-8: its contents can't be shown.
    Binary {
        /// The file's size.
        total_bytes: u64,
    },
    /// The download failed at `at`; tried again later.
    Unavailable {
        /// When it failed.
        at: Timestamp,
    },
}

impl FilePreview {
    /// The preview of `bytes`, the contents of `blob`, showing at most
    /// `budget` bytes of text.
    #[must_use]
    pub fn of(blob: &BlobRef, bytes: &[u8], budget: usize) -> Self {
        let total_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let contents = match std::str::from_utf8(bytes) {
            Ok(text) => {
                let mut end = text.len().min(budget.min(FILE_PREVIEWS_MAX_BYTES));
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                PreviewContents::Text {
                    revealed: batonly_core::text::reveal_hidden(&text[..end]),
                    shown_bytes: u64::try_from(end).unwrap_or(u64::MAX),
                    total_bytes,
                    truncated: end < text.len(),
                }
            }
            Err(_) => PreviewContents::Binary { total_bytes },
        };
        Self {
            blob_id: blob.id.clone(),
            sha256: blob.sha256.clone(),
            contents,
        }
    }

    /// A download of `blob` that failed at `at`.
    #[must_use]
    pub fn unavailable(blob: &BlobRef, at: Timestamp) -> Self {
        Self {
            blob_id: blob.id.clone(),
            sha256: blob.sha256.clone(),
            contents: PreviewContents::Unavailable { at },
        }
    }

    /// Whether this previews `blob`.
    #[must_use]
    pub fn is_of(&self, blob: &BlobRef) -> bool {
        self.blob_id == blob.id && self.sha256 == blob.sha256
    }

    /// Whether B is shown all there is to show of the file: its whole text,
    /// or that it is not text.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        matches!(
            self.contents,
            PreviewContents::Text {
                truncated: false,
                ..
            } | PreviewContents::Binary { .. }
        )
    }

    /// Bytes of text this preview shows.
    #[must_use]
    pub fn text_bytes(&self) -> usize {
        match &self.contents {
            PreviewContents::Text { shown_bytes, .. } => {
                usize::try_from(*shown_bytes).unwrap_or(usize::MAX)
            }
            _ => 0,
        }
    }
}

impl TaskRecord {
    /// Take a signed usage record's totals ([`Consumption::note`]) and, in
    /// the same step, say whether it is the live session's own final record:
    /// `live` is true only for a record returned by the task's live session
    /// (`stop_with_record`), never for one rebuilt from stored totals. A
    /// taken live final record marks its `seq` in the starter block; any
    /// other taken record clears a stale mark, so a rebuild stored later is
    /// never read as live (12Q-S-11). A record that is not taken changes
    /// nothing. Returns whether it was taken.
    pub fn note_usage_record(&mut self, record: &Value, live: bool) -> bool {
        if !self.consumption.note(record) {
            return false;
        }
        if let Some(s) = self.starter.as_mut() {
            let is_final = record.get("final").and_then(Value::as_bool) == Some(true);
            s.live_final_seq = (live && is_final).then(|| self.consumption.seq());
        }
        true
    }

    /// The current `AUTH_REQUIRED` waits for B on the runtime's own
    /// request, mid-task, and on nothing of A's: an answer of A's waiting
    /// for B ([`Self::answer_approval`]) wins over a mid-task flag
    /// (connector-NEW-1), so B is always shown, and approves, the message
    /// that would reach the runtime.
    #[must_use]
    pub fn awaits_runtime_request(&self) -> bool {
        self.mid_task_approval && !self.answer_approval
    }

    /// The message B's current approval is about: A's latest, an answer,
    /// when the wait is for an answer ([`Self::answer_approval`]); A's first
    /// otherwise (the task's start, or the runtime's own mid-task request,
    /// which shows the task).
    #[must_use]
    pub fn message_awaiting_approval(&self) -> Option<&Message> {
        if self.answer_approval {
            self.messages.last()
        } else {
            self.messages.first()
        }
    }

    /// The files of [`Self::message_awaiting_approval`].
    #[must_use]
    pub fn files_awaiting_approval(&self) -> Vec<BlobRef> {
        self.message_awaiting_approval()
            .map(|m| m.parts.iter().filter_map(BlobRef::from_part).collect())
            .unwrap_or_default()
    }

    /// The files of [`Self::message_awaiting_approval`] B is not shown in
    /// full by `previews`: none yet, a failed download, or only the start
    /// of the text.
    #[must_use]
    pub fn files_not_shown(&self, previews: &[FilePreview]) -> Vec<BlobRef> {
        self.files_awaiting_approval()
            .into_iter()
            .filter(|r| !previews.iter().any(|p| p.is_of(r) && p.is_complete()))
            .collect()
    }
}

/// A Mode 2 attempt waiting for its first key (`credential.request`,
/// `missing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyWait {
    /// The task ends `FAILED` (`credential_missing`) at this time.
    pub deadline: Timestamp,
    /// When the request was last sent.
    pub last_request: Timestamp,
}

impl std::fmt::Debug for TaskRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskRecord")
            .field("task_id", &self.task_id)
            .field("state", &self.state)
            .field("grant_id", &self.grant_id)
            .field("agent_id", &self.agent_id)
            .field("mode", &self.mode)
            .field("attempt", &self.attempt)
            .field("runtime", &self.runtime)
            .field("messages", &self.messages.len())
            .field("attachments", &self.attachments.len())
            .field("artifacts", &self.artifacts.len())
            .finish_non_exhaustive()
    }
}

/// Told of every task write the store commits (#387 PR F1): the daemon's
/// event log ([`crate::daemon::events`]). Called after the commit, with no
/// store lock held; it must not call back into the store or wait.
pub(crate) trait TaskObserver: Send + Sync {
    /// Task `t` was inserted (`before` is `None`) or updated from state
    /// `before`.
    fn task_written(&self, before: Option<TaskState>, t: &TaskRecord);
    /// Task `task_id`, whose record does not parse, was ended `FAILED`
    /// from state `before` ([`TaskStore::fail_unreadable_task`]).
    fn task_failed_unreadable(&self, task_id: &str, before: Option<TaskState>);
    /// A grant write was committed (#387 PR G1): a revision stored, a
    /// revocation begun, finished or dropped, a grant set aside. The
    /// observer reads the grants later, never here.
    fn grants_written(&self) {}
}

/// The store's [`TaskObserver`], set once.
#[derive(Default)]
struct Observer(std::sync::OnceLock<Arc<dyn TaskObserver>>);

impl std::fmt::Debug for Observer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "Observer(set)"
        } else {
            "Observer(none)"
        })
    }
}

/// The store. Safe to share between tasks; each call holds the connection
/// for one short transaction.
#[derive(Debug)]
pub struct TaskStore {
    conn: Mutex<Connection>,
    /// Told of each committed task write ([`Self::set_observer`]).
    observer: Observer,
    crash_after: Mutex<Option<TaskState>>,
    crashed: AtomicBool,
    /// A purge's WAL truncation could not finish (a reader held the log):
    /// retried at every task sweep until it does.
    checkpoint_owed: AtomicBool,
    /// When the sweep last erased the tasks of ended requesters (ms).
    /// When the sweep last looked for the tasks of ended requesters: a
    /// monotonic instant, so a clock that goes back delays nothing.
    last_ended_erase: Mutex<Option<std::time::Instant>>,
    /// The tasks an unpair erased, for the wire store to erase what it holds
    /// of them ([`Self::take_erased_for`]).
    erased_ids: Mutex<Vec<(std::time::Instant, ErasedTask)>>,
    /// Rows [`Self::skip_row`] has reported in this run.
    skipped: Mutex<std::collections::HashSet<String>>,
    /// Where the context tombstone key comes from (`tombstone.key` beside
    /// the database).
    pub(crate) tombstones: crate::instances::tombstone::Tombstones,
}

/// Where a stored document stopped parsing: the kind and place of the
/// error, never serde's own text, which can quote the document.
fn parse_fault(e: &serde_json::Error) -> String {
    format!(
        "{:?} error at line {}, column {}",
        e.classify(),
        e.line(),
        e.column()
    )
}

/// Truncate the write-ahead log of `conn`'s database, so the text of rows
/// just deleted (kept in the log's earlier frames) is gone from the disk too.
/// `Ok(true)`: truncated. `Ok(false)`: another connection held the log past
/// the busy timeout, so only what it let through was checkpointed; the caller
/// must say so and try again. It never blocks past the connection's busy
/// timeout, so it cannot deadlock against another reader.
pub(crate) fn checkpoint_truncate(conn: &Connection) -> Result<bool, rusqlite::Error> {
    // The store's mutex is held meanwhile, so a reader that holds the log
    // stalls every call for as long as this waits: a short wait, then the
    // caller owes the truncation and tries again (#597, N-1).
    conn.busy_timeout(CHECKPOINT_WAIT)?;
    let busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0)
    });
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(busy? == 0)
}

/// Record in the store whether a log truncation is owed, so a restart that
/// cannot truncate either keeps trying (#597). Best effort, and logged.
fn persist_owed(conn: &Connection, owed: bool) {
    if let Err(e) = conn.execute(
        "INSERT INTO counters (name, value) VALUES ('truncate_owed', ?1)
         ON CONFLICT (name) DO UPDATE SET value = ?1",
        [i64::from(owed)],
    ) {
        batonly_core::elog!(
            "batonly-connector: warning: could not record a pending log truncation: {e}"
        );
    }
}

/// How long a truncation of the write-ahead log waits for a reader.
const CHECKPOINT_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// [`checkpoint_truncate`] for `what`, not silent about a log it could not
/// truncate: it is logged, and the return says so.
pub(crate) fn checkpoint_truncate_logged(conn: &Connection, what: &str) -> bool {
    match checkpoint_truncate(conn) {
        Ok(true) => true,
        Ok(false) => {
            batonly_core::elog!(
                "batonly-connector: warning: the {what} write-ahead log could not be truncated (another reader holds it); text of deleted rows may stay in it until it is, tried again at the next sweep"
            );
            false
        }
        Err(e) => {
            batonly_core::elog!(
                "batonly-connector: warning: the {what} write-ahead log could not be truncated ({e}); text of deleted rows may stay in it until it is, tried again at the next sweep"
            );
            false
        }
    }
}

pub(crate) fn corrupt(e: impl std::fmt::Display) -> StoreError {
    StoreError::Corrupt(e.to_string())
}

fn state_str(s: TaskState) -> &'static str {
    s.as_str()
}

const OPEN_STATES: [TaskState; 4] = [
    TaskState::Submitted,
    TaskState::Working,
    TaskState::InputRequired,
    TaskState::AuthRequired,
];

/// Every stored grant, and the revocations started but not finished
/// (`(grant_id, reason)`), read together ([`TaskStore::grants_with_pending`]).
pub type GrantsAndPending = (Vec<Grant>, Vec<(Uuid7, String)>);

/// [`crate::sqlite_open::open_retrying`] for the task store at `path`.
fn retrying<T>(
    path: &Path,
    retry: &crate::sqlite_open::Retry<'_>,
    open: impl FnMut() -> rusqlite::Result<Connection>,
    setup: impl FnMut(Connection) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    crate::sqlite_open::open_retrying(
        retry,
        open,
        setup,
        |e| match e {
            StoreError::Sqlite(e) => Some(e),
            _ => None,
        },
        |e| match e {
            StoreError::Sqlite(e) => StoreError::Unopenable {
                file: crate::sqlite_open::file_name(path),
                path: path.into(),
                cause: e,
            },
            other => other,
        },
    )
}

impl TaskStore {
    /// Open (creating if needed) the store at `path` and migrate it.
    ///
    /// When the file opened but a later statement of the setup could not
    /// open its `-wal` or `-shm` file (plain `SQLITE_CANTOPEN`), it is
    /// opened again for a moment (#1337, [`crate::sqlite_open`]).
    ///
    /// # Errors
    ///
    /// SQLite errors, or [`StoreError::TooNew`]. [`StoreError::Unopenable`]:
    /// still so after trying again.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::open_paced(path, &crate::sqlite_open::DEFAULT)
    }

    /// [`Self::open`] with its retry's bound and clock.
    pub(crate) fn open_paced(
        path: &Path,
        retry: &crate::sqlite_open::Retry<'_>,
    ) -> Result<Self, StoreError> {
        retrying(
            path,
            retry,
            || crate::sqlite_open::connect(path),
            |conn| Self::init(conn, crate::instances::tombstone::Tombstones::beside(path)),
        )
    }

    /// A private in-memory store, for tests.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(
            Connection::open_in_memory()?,
            crate::instances::tombstone::Tombstones::in_memory(),
        )
    }

    /// Open an existing store for reading only, from another process than
    /// the connector (the desktop app): it is never created, migrated or
    /// written, and its schema must be exactly this build's.
    ///
    /// When the file opened but a later statement of the setup could not
    /// open its `-wal` or `-shm` file (plain `SQLITE_CANTOPEN`), it is
    /// opened again for a moment (#1337, [`crate::sqlite_open`]).
    ///
    /// # Errors
    ///
    /// SQLite errors (no such file), [`StoreError::TooNew`] or
    /// [`StoreError::TooOld`]. [`StoreError::Unopenable`]: still so after
    /// trying again.
    pub fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        Self::open_read_only_paced(path, &crate::sqlite_open::DEFAULT)
    }

    /// [`Self::open_read_only`], tried again as [`Self::open_paced`] is.
    pub(crate) fn open_read_only_paced(
        path: &Path,
        retry: &crate::sqlite_open::Retry<'_>,
    ) -> Result<Self, StoreError> {
        retrying(
            path,
            retry,
            || crate::sqlite_open::connect_read_only(path),
            Self::init_read_only,
        )
    }

    fn init_read_only(conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
        if version > known {
            return Err(StoreError::TooNew(version));
        }
        if version < known {
            return Err(StoreError::TooOld(version));
        }
        Ok(Self {
            conn: Mutex::new(conn),
            observer: Observer::default(),
            crash_after: Mutex::new(None),
            crashed: AtomicBool::new(false),
            checkpoint_owed: AtomicBool::new(false),
            last_ended_erase: Mutex::new(None),
            erased_ids: Mutex::new(Vec::new()),
            skipped: Mutex::default(),
            tombstones: crate::instances::tombstone::Tombstones::Unavailable,
        })
    }

    fn init(
        mut conn: Connection,
        tombstones: crate::instances::tombstone::Tombstones,
    ) -> Result<Self, StoreError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Before this build writes anything: a newer build's store is not
        // modified by it, not even switched to WAL (#278).
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
        if version > known {
            return Err(StoreError::TooNew(version));
        }
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        // Deleted rows (a context row replaced by its tombstone, a purged
        // copy's rows) are overwritten in the file, not left in free pages;
        // copies already in the write-ahead log stay until it is truncated.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        // A log an earlier run left with deleted text in it (it died before
        // its truncation, or a reader held it) is truncated now (#597, S-3).
        // One it cannot truncate stays owed, in the store too, so every sweep
        // (and the next start) tries again.
        let owed = !checkpoint_truncate_logged(&conn, "task store");
        let was_owed = conn
            .query_row(
                "SELECT value FROM counters WHERE name = 'truncate_owed'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some_and(|v| v == 1);
        if owed != was_owed {
            persist_owed(&conn, owed);
        }
        Ok(Self {
            conn: Mutex::new(conn),
            observer: Observer::default(),
            crash_after: Mutex::new(None),
            crashed: AtomicBool::new(false),
            checkpoint_owed: AtomicBool::new(owed),
            last_ended_erase: Mutex::new(None),
            erased_ids: Mutex::new(Vec::new()),
            skipped: Mutex::default(),
            tombstones,
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A stored row that does not parse costs that row, not the query that
    /// met it (audit CN-10): the row is left out of the result and reported
    /// here, once per run (some queries run on every tick), by its table,
    /// key and size and what was wrong, never by its content.
    fn skip_row(&self, table: &str, key: &str, bytes: usize, fault: &str) {
        let first = self
            .skipped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(format!("{table}/{key}"));
        if first {
            batonly_core::elog!(
                "batonly-connector: warning: the stored {table} row {key} ({bytes} bytes) does not parse ({fault}); it is left out"
            );
        }
    }

    /// The task records of `rows` (`(task_id, record)`), without those that
    /// do not parse ([`Self::skip_row`]).
    fn parsed_tasks(&self, rows: Vec<(String, String)>) -> Vec<TaskRecord> {
        rows.into_iter()
            .filter_map(|(id, rec)| match serde_json::from_str(&rec) {
                Ok(t) => Some(t),
                Err(e) => {
                    self.skip_row("task", &id, rec.len(), &parse_fault(&e));
                    None
                }
            })
            .collect()
    }

    /// Fault injection for crash tests: once a write leaves a task in
    /// `state`, every later write fails with [`StoreError::Injected`], as if
    /// the process had died right after that commit. Reads keep working.
    /// Only built for tests (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    pub fn crash_after_state(&self, state: TaskState) {
        *self
            .crash_after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
    }

    pub(crate) fn alive(&self) -> Result<(), StoreError> {
        if self.crashed.load(Ordering::SeqCst) {
            Err(StoreError::Injected)
        } else {
            Ok(())
        }
    }

    /// Tell `observer` of every task write committed from now on (once:
    /// a second call changes nothing).
    pub(crate) fn set_observer(&self, observer: Arc<dyn TaskObserver>) {
        let _ = self.observer.0.set(observer);
    }

    /// After a commit: tell the observer, with no lock held.
    fn observe(&self, before: Option<TaskState>, t: &TaskRecord) {
        if let Some(o) = self.observer.0.get() {
            o.task_written(before, t);
        }
    }

    /// After a grant write's commit: tell the observer, with no lock held.
    fn grants_observed(&self) {
        if let Some(o) = self.observer.0.get() {
            o.grants_written();
        }
    }

    fn committed(&self, state: TaskState) {
        let trigger = *self
            .crash_after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if trigger == Some(state) {
            self.crashed.store(true, Ordering::SeqCst);
        }
    }

    /// The schema version.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Fault injection: every write from now on fails with
    /// [`StoreError::Injected`]; reads keep working. Only built for tests
    /// (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    pub fn crash_now(&self) {
        self.crashed.store(true, Ordering::SeqCst);
    }

    /// Store a grant revision if it is newer than the stored one. Returns
    /// whether it was stored.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn put_grant(&self, grant: &Grant) -> Result<bool, StoreError> {
        self.alive()?;
        let stored = put_grant_in(&self.lock(), grant)?;
        if stored {
            self.grants_observed();
        }
        Ok(stored)
    }

    /// B's own key change, step 8 (#279): A's conversation contexts of the
    /// grant the old key signed belong to the grant that replaces it, so the
    /// conversations carry on. Safe to repeat.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn carry_contexts(&self, from: &Uuid7, to: &Uuid7) -> Result<usize, StoreError> {
        self.alive()?;
        Ok(self.lock().execute(
            "UPDATE OR IGNORE contexts SET grant_id = ?2 WHERE grant_id = ?1",
            params![from.as_str(), to.as_str()],
        )?)
    }

    /// B's own key change, step 8 (#279): drop every payload still queued
    /// for A (none of it was sealed yet; it belongs to tasks admitted under
    /// the old identity, such as a "usage due" marker), so the new key never
    /// signs an event or usage record for such a task. Returns how many.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn clear_outbound(&self) -> Result<usize, StoreError> {
        self.alive()?;
        Ok(self.lock().execute("DELETE FROM outbox", [])?)
    }

    /// Revocation step 1: store the revoked revision and mark the revocation
    /// pending, in one transaction. [`Self::finish_revocation`] clears the
    /// mark; a connector that dies in between finishes it on restart.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn begin_revocation(&self, revoked: &Grant, reason: &str) -> Result<(), StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        put_grant_in(&tx, revoked)?;
        // An upsert, not `INSERT OR REPLACE`: a revocation already pending
        // keeps how far it got (`stopped`, `audit_failures`).
        tx.execute(
            "INSERT INTO pending_revocations (grant_id, reason) VALUES (?1, ?2) \
             ON CONFLICT (grant_id) DO UPDATE SET reason = excluded.reason",
            params![revoked.grant_id.as_str(), reason],
        )?;
        tx.commit()?;
        drop(conn);
        self.grants_observed();
        Ok(())
    }

    /// The last head written to the grant's audit log, if one was stored:
    /// the anchor the log is verified against when it is opened again
    /// (audit CN-08).
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt row.
    pub fn audit_head(&self, grant_id: &Uuid7) -> Result<Option<AuditHead>, StoreError> {
        let row: Option<(i64, String)> = self
            .lock()
            .query_row(
                "SELECT seq, hash FROM audit_heads WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(seq, hash)| {
            Ok(AuditHead {
                seq: u64::try_from(seq).map_err(corrupt)?,
                hash,
            })
        })
        .transpose()
    }

    /// Store `head` as the grant's audit log head, or forget it (`None`:
    /// the log starts again).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn set_audit_head(
        &self,
        grant_id: &Uuid7,
        head: Option<&AuditHead>,
    ) -> Result<(), StoreError> {
        self.alive()?;
        let conn = self.lock();
        match head {
            Some(h) => conn.execute(
                "INSERT INTO audit_heads (grant_id, seq, hash) VALUES (?1, ?2, ?3)
                 ON CONFLICT (grant_id) DO UPDATE SET seq = ?2, hash = ?3, restart_pending = 0",
                params![
                    grant_id.as_str(),
                    i64::try_from(h.seq).map_err(corrupt)?,
                    h.hash
                ],
            )?,
            None => conn.execute(
                "DELETE FROM audit_heads WHERE grant_id = ?1",
                [grant_id.as_str()],
            )?,
        };
        Ok(())
    }

    /// Mark that a restart of the grant's audit log is planned while its
    /// stored head is still the earlier log's: only with this mark may a
    /// log that begins the restart be opened without that head (audit
    /// CN-08). Cleared with the head ([`Self::set_audit_head`]). Nothing is
    /// marked when no head is stored.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn mark_audit_restart(&self, grant_id: &Uuid7) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "UPDATE audit_heads SET restart_pending = 1 WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        Ok(())
    }

    /// Clear [`Self::mark_audit_restart`]'s mark, keeping the head: the
    /// restart did not happen.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn clear_audit_restart(&self, grant_id: &Uuid7) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "UPDATE audit_heads SET restart_pending = 0 WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        Ok(())
    }

    /// Whether [`Self::mark_audit_restart`] marked the grant's stored head.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn audit_restart_marked(&self, grant_id: &Uuid7) -> Result<bool, StoreError> {
        Ok(self
            .lock()
            .query_row(
                "SELECT restart_pending FROM audit_heads WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Revocations started but not finished: `(grant_id, reason)`.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt row.
    pub fn pending_revocations(&self) -> Result<Vec<(Uuid7, String)>, StoreError> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT grant_id, reason FROM pending_revocations")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (g, reason) = r?;
            Ok((g.parse().map_err(corrupt)?, reason))
        })
        .collect()
    }

    /// The last revocation step: queue `grant.revoke` and clear the pending
    /// mark, in one transaction.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn finish_revocation(
        &self,
        grant_id: &Uuid7,
        now: Timestamp,
        out: &[OutboxMessage],
    ) -> Result<(), StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        write_outbound(&tx, None, now, out)?;
        tx.execute(
            "DELETE FROM pending_revocations WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        tx.commit()?;
        drop(conn);
        self.grants_observed();
        Ok(())
    }

    /// Drop the pending revocation of `grant_id`, whose grant is no longer
    /// stored (gone, or set aside): there is nothing left to finish.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn drop_pending_revocation(&self, grant_id: &Uuid7) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "DELETE FROM pending_revocations WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        self.grants_observed();
        Ok(())
    }

    /// How far the pending revocation of `grant_id` got, or `None` if
    /// none is pending (audit CN-05).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn revocation_progress(
        &self,
        grant_id: &Uuid7,
    ) -> Result<Option<RevocationProgress>, StoreError> {
        Ok(self
            .lock()
            .query_row(
                "SELECT stopped, audit_failures FROM pending_revocations WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| {
                    Ok(RevocationProgress {
                        stopped: r.get::<_, i64>(0)? != 0,
                        audit_failures: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(u32::MAX),
                    })
                },
            )
            .optional()?)
    }

    /// Record that the pending revocation of `grant_id` has stopped the
    /// grant's work and told A how its tasks ended: a retry only writes the
    /// audit record and sends `grant.revoke` (audit CN-05).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn mark_revocation_stopped(&self, grant_id: &Uuid7) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "UPDATE pending_revocations SET stopped = 1 WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        Ok(())
    }

    /// Count one more failure to write the audit record of the pending
    /// revocation of `grant_id`; returns the count (0 if none is pending).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn note_revocation_audit_failure(&self, grant_id: &Uuid7) -> Result<u32, StoreError> {
        self.alive()?;
        let conn = self.lock();
        conn.execute(
            "UPDATE pending_revocations SET audit_failures = audit_failures + 1 WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        let n: Option<i64> = conn
            .query_row(
                "SELECT audit_failures FROM pending_revocations WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(n.map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)))
    }

    /// Move the stored grant `grant_id` out of the grants into the
    /// `set_aside` table, if it does not parse (audit CN-10). Afterwards
    /// the grant is unknown to the store: admission refuses its tasks as
    /// `grant_unknown`, and a new grant can be issued to its requester. The
    /// row is kept as it was, for B to look at, and a revocation pending
    /// for it is dropped. Returns whether a row moved; a grant that parses
    /// is never moved.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn set_aside_grant(&self, grant_id: &Uuid7, now: Timestamp) -> Result<bool, StoreError> {
        self.set_aside_grant_if(grant_id, now, |g| g.is_none())
    }

    /// Move the stored grant `grant_id` into the `set_aside` table, as
    /// [`Self::set_aside_grant`] does, if it reads, is active and names a
    /// provider other than `current`, this computer's device ID now (C17,
    /// #1418): a grant issued under an earlier identity of this computer
    /// (its key store lost the identity, for example after a Windows
    /// password reset). No revoked revision can be signed for it, so it
    /// can never be revoked the usual way. Afterwards admission refuses its
    /// tasks as `grant_unknown`, and a new grant issued to its requester
    /// starts fresh. A grant of this computer's current identity, a revoked
    /// one, or one that does not read is never moved here.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn set_aside_grant_of_old_identity(
        &self,
        grant_id: &Uuid7,
        current: &DeviceId,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        self.set_aside_grant_if(grant_id, now, |g| {
            g.is_some_and(|g| {
                g.status == batonly_core::grant::GrantStatus::Active && &g.provider != current
            })
        })
    }

    /// The one move of the two set-asides above: the stored row of
    /// `grant_id`, if `moves` says so of it as it reads (`None`: it does
    /// not parse), goes to `set_aside`, out of the grants, with a
    /// revocation pending for it. Whether a row moved.
    fn set_aside_grant_if(
        &self,
        grant_id: &Uuid7,
        now: Timestamp,
        moves: impl FnOnce(Option<&Grant>) -> bool,
    ) -> Result<bool, StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let doc: Option<String> = tx
            .query_row(
                "SELECT doc FROM grants WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(doc) = doc else {
            return Ok(false);
        };
        let read = serde_json::from_str::<Value>(&doc)
            .ok()
            .and_then(|v| Grant::from_value(&v).ok());
        if !moves(read.as_ref()) {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO set_aside (tbl, row_key, set_aside_at, doc) VALUES ('grants', ?1, ?2, ?3)",
            params![grant_id.as_str(), now.unix_millis(), doc],
        )?;
        tx.execute(
            "DELETE FROM grants WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        // A revocation pending for it can never finish: no revoked
        // revision can be signed for a grant that does not read, nor with
        // a key this computer no longer holds.
        tx.execute(
            "DELETE FROM pending_revocations WHERE grant_id = ?1",
            [grant_id.as_str()],
        )?;
        tx.commit()?;
        drop(conn);
        self.grants_observed();
        Ok(true)
    }

    /// The open tasks (by their `state` column) whose record does not
    /// parse, which every other query leaves out (audit CN-10): what is
    /// known of each from its columns, and its runtime handle if that part
    /// of the record can still be read.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn unreadable_open_tasks(&self) -> Result<Vec<UnreadableTask>, StoreError> {
        let rows: Vec<(String, String, String, String, String)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(
                "SELECT task_id, requester, grant_id, context_id, record FROM tasks \
                 WHERE state IN (?1, ?2, ?3, ?4) ORDER BY created_at, task_id",
            )?;
            stmt.query_map(
                params![
                    OPEN_STATES[0].as_str(),
                    OPEN_STATES[1].as_str(),
                    OPEN_STATES[2].as_str(),
                    OPEN_STATES[3].as_str()
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?
            .collect::<Result<_, _>>()?
        };
        let mut out = Vec::new();
        for (task_id, requester, grant_id, context_id, rec) in rows {
            if serde_json::from_str::<TaskRecord>(&rec).is_ok() {
                continue;
            }
            let doc = serde_json::from_str::<Value>(&rec).ok();
            let part = |p: &str| doc.as_ref().and_then(|v| v.pointer(p)).cloned();
            let handle = part("/runtime/handle")
                .and_then(|h| serde_json::from_value::<RuntimeHandle>(h).ok());
            let mode = part("/mode").and_then(|m| serde_json::from_value::<Mode>(m).ok());
            let mut credential_ids: Vec<String> = part("/credential/credential_id")
                .and_then(|c| c.as_str().map(str::to_owned))
                .into_iter()
                .collect();
            credential_ids.extend(
                part("/credential/replaced")
                    .and_then(|r| r.as_array().cloned())
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(str::to_owned)),
            );
            out.push(UnreadableTask {
                task_id,
                requester: requester.parse().ok(),
                grant_id,
                context_id,
                handle,
                mode,
                credential_ids,
            });
        }
        Ok(out)
    }

    /// End an open task whose record does not parse: its `state` column
    /// becomes `FAILED` (the record is left as it is, and goes with the
    /// task at the end of retention) and `out` is queued, in one
    /// transaction. Returns whether the task was still open.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn fail_unreadable_task(
        &self,
        task_id: &str,
        now: Timestamp,
        out: &[OutboxMessage],
    ) -> Result<bool, StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        // The state it leaves, for the observer (an approval that ends).
        let before: Option<String> = tx
            .query_row(
                "SELECT state FROM tasks WHERE task_id = ?1",
                [task_id],
                |r| r.get(0),
            )
            .optional()?;
        let changed = tx.execute(
            "UPDATE tasks SET state = ?2, updated_at = ?3, terminal_at = ?3 \
             WHERE task_id = ?1 AND state IN (?4, ?5, ?6, ?7)",
            params![
                task_id,
                TaskState::Failed.as_str(),
                now.unix_millis(),
                OPEN_STATES[0].as_str(),
                OPEN_STATES[1].as_str(),
                OPEN_STATES[2].as_str(),
                OPEN_STATES[3].as_str()
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        starter::end_unreadable_in(&tx, task_id, now, false)?;
        write_outbound(&tx, Some(task_id), now, out)?;
        tx.commit()?;
        drop(conn);
        if let Some(o) = self.observer.0.get() {
            let before =
                before.and_then(|b| TaskState::ALL.iter().copied().find(|k| k.as_str() == b));
            o.task_failed_unreadable(task_id, before);
        }
        Ok(true)
    }

    /// The stored (current) revision of a grant.
    ///
    /// # Errors
    ///
    /// SQLite errors, or a stored grant that does not parse.
    pub fn grant(&self, grant_id: &Uuid7) -> Result<Option<Grant>, StoreError> {
        let doc: Option<String> = self
            .lock()
            .query_row(
                "SELECT doc FROM grants WHERE grant_id = ?1",
                [grant_id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        doc.map(|d| {
            let v: Value = serde_json::from_str(&d).map_err(corrupt)?;
            Grant::from_value(&v).map_err(corrupt)
        })
        .transpose()
    }

    /// Every stored grant (the current revision of each, revoked ones
    /// included), oldest grant ID first. A stored grant that does not parse
    /// is left out and reported ([`Self::skip_row`]): it must not hide the
    /// others, which the connector needs to start.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn grants(&self) -> Result<Vec<Grant>, StoreError> {
        let docs = {
            let conn = self.lock();
            let mut stmt = conn.prepare("SELECT grant_id, doc FROM grants ORDER BY grant_id")?;
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut out = Vec::with_capacity(docs.len());
        for (id, d) in docs {
            match serde_json::from_str::<Value>(&d) {
                Ok(v) => match Grant::from_value(&v) {
                    Ok(g) => out.push(g),
                    // Not the error's text: it can quote the document.
                    Err(_) => self.skip_row("grant", &id, d.len(), "not a valid grant"),
                },
                Err(e) => self.skip_row("grant", &id, d.len(), &parse_fault(&e)),
            }
        }
        Ok(out)
    }

    /// Every stored grant and the revocations started but not finished, read
    /// under ONE lock: a `begin_revocation` commits the grant and its pending
    /// row together, so a reader that took them in two reads could see the old
    /// grant with the new pending row (`grant.changed` then said `active`,
    /// revision N, `revoking`).
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt row.
    pub fn grants_with_pending(&self) -> Result<GrantsAndPending, StoreError> {
        let (docs, pending) = {
            let conn = self.lock();
            let mut stmt = conn.prepare("SELECT grant_id, doc FROM grants ORDER BY grant_id")?;
            let docs = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut stmt = conn.prepare("SELECT grant_id, reason FROM pending_revocations")?;
            let pending = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            (docs, pending)
        };
        let mut out = Vec::with_capacity(docs.len());
        for (id, d) in docs {
            match serde_json::from_str::<Value>(&d) {
                Ok(v) => match Grant::from_value(&v) {
                    Ok(g) => out.push(g),
                    Err(_) => self.skip_row("grant", &id, d.len(), "not a valid grant"),
                },
                Err(e) => self.skip_row("grant", &id, d.len(), &parse_fault(&e)),
            }
        }
        let pending = pending
            .into_iter()
            .map(|(g, reason)| Ok((g.parse().map_err(corrupt)?, reason)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        Ok((out, pending))
    }

    /// The runtime context for A's `context_id` under `grant_id`, minted
    /// with `mint` the first time (threat model RT-11).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn runtime_context(
        &self,
        grant_id: &Uuid7,
        context_id: &str,
        mint: impl FnOnce() -> String,
    ) -> Result<String, StoreError> {
        let conn = self.lock();
        let found: Option<String> = conn
            .query_row(
                "SELECT runtime_context_id FROM contexts WHERE grant_id = ?1 AND context_id = ?2",
                params![grant_id.as_str(), context_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(f) = found {
            return Ok(f);
        }
        let id = mint();
        conn.execute(
            "INSERT INTO contexts (grant_id, context_id, runtime_context_id) VALUES (?1, ?2, ?3)",
            params![grant_id.as_str(), context_id, id],
        )?;
        Ok(id)
    }

    /// The runtime context A's `context_id` under `grant_id` maps to, and
    /// whether a message B did not approve went into it; `None` before the
    /// first task.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn context_mapping(
        &self,
        grant_id: &Uuid7,
        context_id: &str,
    ) -> Result<Option<(String, bool)>, StoreError> {
        Ok(self
            .lock()
            .query_row(
                "SELECT runtime_context_id, unapproved FROM contexts \
                 WHERE grant_id = ?1 AND context_id = ?2",
                params![grant_id.as_str(), context_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?)
    }

    /// Map A's `context_id` under `grant_id` to `runtime_context_id`,
    /// recording whether a message B did not approve went into it.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn map_runtime_context(
        &self,
        grant_id: &Uuid7,
        context_id: &str,
        runtime_context_id: &str,
        unapproved: bool,
    ) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "INSERT INTO contexts (grant_id, context_id, runtime_context_id, unapproved) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (grant_id, context_id) DO UPDATE SET \
             runtime_context_id = excluded.runtime_context_id, unapproved = excluded.unapproved",
            params![
                grant_id.as_str(),
                context_id,
                runtime_context_id,
                unapproved
            ],
        )?;
        Ok(())
    }

    /// What B is shown of the files of task `task_id`'s message waiting for
    /// approval, as loaded so far.
    ///
    /// # Errors
    ///
    /// SQLite errors, or a stored preview that does not parse.
    pub fn file_previews(&self, task_id: &str) -> Result<Vec<FilePreview>, StoreError> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT preview FROM approval_files WHERE task_id = ?1 ORDER BY blob_id")?;
        let docs = stmt
            .query_map(params![task_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        docs.iter()
            .map(|d| serde_json::from_str(d).map_err(corrupt))
            .collect()
    }

    /// Store `previews` for task `task_id` (replacing earlier ones of the
    /// same blobs) if it still waits for approval of the message
    /// `message_id`. Returns whether they were stored.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn put_file_previews(
        &self,
        task_id: &str,
        message_id: &str,
        previews: &[FilePreview],
    ) -> Result<bool, StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let waiting = read_task(&tx, task_id)?.is_some_and(|t| {
            t.state == TaskState::AuthRequired
                && !t.awaits_runtime_request()
                && t.message_awaiting_approval()
                    .is_some_and(|m| m.message_id == message_id)
        });
        if !waiting {
            return Ok(false);
        }
        for p in previews {
            tx.execute(
                "INSERT OR REPLACE INTO approval_files (task_id, blob_id, preview) VALUES (?1, ?2, ?3)",
                params![task_id, p.blob_id, serde_json::to_string(p).map_err(corrupt)?],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Point A's `context_id` under `grant_id` at a fresh runtime context
    /// (minted with `mint`) if it still maps to `from`, and return the
    /// runtime context it maps to now. A context another call already moved
    /// on keeps its newer runtime context, so one lost turn rotates it once.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn rotate_runtime_context(
        &self,
        grant_id: &Uuid7,
        context_id: &str,
        from: &str,
        mint: impl FnOnce() -> String,
    ) -> Result<String, StoreError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let now = rotate_context_in(&tx, grant_id, context_id, from, &mint())?;
        tx.commit()?;
        Ok(now)
    }

    /// Insert a new task with the payloads that report it, atomically.
    ///
    /// # Errors
    ///
    /// [`StoreError::Duplicate`] if A's `messageId` already made a task.
    pub fn insert_task(&self, task: &TaskRecord, out: &[OutboxMessage]) -> Result<(), StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        insert_row(&tx, task)?;
        write_outbound(&tx, Some(&task.task_id), task.updated_at, out)?;
        tx.commit()?;
        drop(conn);
        self.committed(task.state);
        self.observe(None, task);
        Ok(())
    }

    /// A new attempt of `old_id`, in one transaction: `f` changes the old
    /// task's record (linking it to `new`) and returns the payloads that
    /// report that, or `None` to write nothing; then `new` is inserted with
    /// `new_out`. The old task's payloads are queued first. Returns the old
    /// task as updated, or `None` if it does not exist or `f` declined.
    ///
    /// # Errors
    ///
    /// [`StoreError::Duplicate`] if `new`'s `messageId` already made a task;
    /// SQLite errors or a corrupt record. Nothing is written then.
    pub fn insert_resubmission<F>(
        &self,
        old_id: &str,
        new: &TaskRecord,
        new_out: &[OutboxMessage],
        f: F,
    ) -> Result<Option<TaskRecord>, StoreError>
    where
        F: FnOnce(&mut TaskRecord) -> Option<Vec<OutboxMessage>>,
    {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let Some(mut old) = read_task(&tx, old_id)? else {
            return Ok(None);
        };
        let old_before = old.state;
        let Some(out) = f(&mut old) else {
            return Ok(None);
        };
        update_row(&tx, &old)?;
        write_outbound(&tx, Some(&old.task_id), old.updated_at, &out)?;
        insert_row(&tx, new)?;
        write_outbound(&tx, Some(&new.task_id), new.updated_at, new_out)?;
        tx.commit()?;
        drop(conn);
        self.committed(old.state);
        self.committed(new.state);
        self.observe(Some(old_before), &old);
        self.observe(None, new);
        Ok(Some(old))
    }

    /// Read-modify-write one task in a transaction. `f` changes the record
    /// and returns the payloads that report the change, or `None` to leave
    /// the task as it was. Returns the updated record, or `None` if the task
    /// does not exist or `f` declined.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt record.
    pub fn update_task<F>(&self, task_id: &str, f: F) -> Result<Option<TaskRecord>, StoreError>
    where
        F: FnOnce(&mut TaskRecord) -> Option<Vec<OutboxMessage>>,
    {
        self.update_task_rotating(task_id, String::new, |t| f(t).map(|out| (out, false)))
    }

    /// [`Self::update_task`], where `f` also says whether to move the task's
    /// A context off the task's runtime context in the same commit, as
    /// [`Self::rotate_runtime_context`] does (with `mint`): an interrupted
    /// task whose lost turn blocks that runtime context.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt record.
    pub fn update_task_rotating<F>(
        &self,
        task_id: &str,
        mint: impl FnOnce() -> String,
        f: F,
    ) -> Result<Option<TaskRecord>, StoreError>
    where
        F: FnOnce(&mut TaskRecord) -> Option<(Vec<OutboxMessage>, bool)>,
    {
        match self.update_task_checked(task_id, mint, |_, _| true, f)? {
            Checked::Updated(t) => Ok(Some(t)),
            Checked::Skipped | Checked::Refused => Ok(None),
        }
    }

    /// [`Self::update_task_rotating`] with a check made **inside the same
    /// transaction**, after `f` decided to write and before it is written
    /// (12c PR 6a2 B1b, G2): `check` reads the task as it is in the
    /// transaction, and on `false` nothing is written
    /// ([`Checked::Refused`]). The check and the write are one atomic step
    /// against every other writer of the store, a copy's suspend or hold
    /// included.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt record.
    pub fn update_task_checked<F>(
        &self,
        task_id: &str,
        mint: impl FnOnce() -> String,
        check: impl FnOnce(&crate::instances::StoreTx<'_, '_>, &TaskRecord) -> bool,
        f: F,
    ) -> Result<Checked, StoreError>
    where
        F: FnOnce(&mut TaskRecord) -> Option<(Vec<OutboxMessage>, bool)>,
    {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let Some(mut task) = read_task(&tx, task_id)? else {
            return Ok(Checked::Skipped);
        };
        let before = task.state;
        let Some((out, rotate)) = f(&mut task) else {
            return Ok(Checked::Skipped);
        };
        if !check(&crate::instances::StoreTx::new(&tx), &task) {
            // Dropped: rolled back, nothing written.
            return Ok(Checked::Refused);
        }
        update_row(&tx, &task)?;
        write_outbound(&tx, Some(&task.task_id), task.updated_at, &out)?;
        if rotate {
            rotate_context_in(
                &tx,
                &task.grant_id,
                &task.context_id,
                &task.runtime.context_id,
                &mint(),
            )?;
        }
        tx.commit()?;
        drop(conn);
        self.committed(task.state);
        self.observe(Some(before), &task);
        Ok(Checked::Updated(task))
    }

    /// Queue payloads not tied to one task (`grant.revoke`, responses that
    /// create no task).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn enqueue(&self, now: Timestamp, out: &[OutboxMessage]) -> Result<(), StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        write_outbound(&tx, None, now, out)?;
        tx.commit()?;
        Ok(())
    }

    /// [`Self::enqueue`] for payloads with a fixed ID: a payload whose ID is
    /// already queued is left as it is (put if absent). Returns how many
    /// were queued. A payload already sent (its row forgotten) is queued
    /// again; the envelope side deduplicates by the ID.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn enqueue_if_absent(
        &self,
        now: Timestamp,
        out: &[OutboxMessage],
    ) -> Result<usize, StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut queued = 0;
        for m in out {
            queued += tx.execute(
                "INSERT OR IGNORE INTO outbox (id, task_id, message, created_at)
                 VALUES (?1, NULL, ?2, ?3)",
                params![
                    m.id,
                    serde_json::to_string(m).map_err(corrupt)?,
                    now.unix_millis()
                ],
            )?;
        }
        tx.commit()?;
        Ok(queued)
    }

    /// Queue `out`, payloads about task `task_id` that change nothing (a
    /// heartbeat, #408), only while the task is `WORKING` with no cancel
    /// pending, checked in the same transaction: none goes after the task
    /// ended. They are not recorded among the task's events. Returns
    /// whether they were queued.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt record.
    pub fn enqueue_while_working(
        &self,
        task_id: &str,
        now: Timestamp,
        out: &[OutboxMessage],
    ) -> Result<bool, StoreError> {
        self.alive()?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let working = read_task(&tx, task_id)?
            .is_some_and(|t| t.state == TaskState::Working && !t.cancel_pending);
        if !working {
            return Ok(false);
        }
        write_outbound(&tx, None, now, out)?;
        tx.commit()?;
        Ok(true)
    }

    /// One task.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt record.
    pub fn task(&self, task_id: &str) -> Result<Option<TaskRecord>, StoreError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        read_task(&tx, task_id)
    }

    /// Whether the task is open, from the `state` column alone: it answers
    /// for a task whose record does not parse. `None` when there is no such
    /// task (or the column holds no known state).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn task_is_open(&self, task_id: &str) -> Result<Option<bool>, StoreError> {
        let state: Option<String> = self
            .lock()
            .query_row(
                "SELECT state FROM tasks WHERE task_id = ?1",
                [task_id],
                |r| r.get(0),
            )
            .optional()?;
        // Parsed as the store parses it elsewhere: a state this build does
        // not know is `None`, not "ended".
        Ok(state.and_then(|s| {
            TaskState::ALL
                .iter()
                .copied()
                .find(|k| k.as_str() == s)
                .map(|k| OPEN_STATES.contains(&k))
        }))
    }

    /// The task A's `messageId` created.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn task_by_message(
        &self,
        requester: &DeviceId,
        message_id: &str,
    ) -> Result<Option<TaskRecord>, StoreError> {
        self.query_tasks(
            "SELECT task_id, record FROM tasks WHERE requester = ?1 AND message_id = ?2",
            params![requester.as_str(), message_id],
        )
        .map(|mut v| v.pop())
    }

    /// Every task in one of `states`, oldest first.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn tasks_in_states(&self, states: &[TaskState]) -> Result<Vec<TaskRecord>, StoreError> {
        let mut out = Vec::new();
        for st in states {
            out.extend(self.query_tasks_with_key(
                "SELECT created_at, task_id, record FROM tasks WHERE state = ?1",
                st.as_str(),
            )?);
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, t)| t).collect())
    }

    /// `CANCELED` tasks whose cancel is not finished (`cancel_pending`:
    /// the runtime stop and A's notice are owed), oldest first. Filtered
    /// in SQLite; a record that does not parse is left out and reported.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn cancel_pending_tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        let mut out = self.query_tasks_with_key(
            "SELECT created_at, task_id, record FROM tasks WHERE state = ?1 \
             AND json_extract(record, '$.cancel_pending') = 1",
            TaskState::Canceled.as_str(),
        )?;
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, t)| t).collect())
    }

    /// `FAILED` tasks still offered to A for resubmission
    /// (`resubmittable: true` in their metadata, no newer attempt), oldest
    /// first. Filtered in SQLite, so the others are not decoded (the
    /// connector checks these every tick, #231).
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn resubmittable_failed_tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        let mut out = self.query_tasks_with_key(
            "SELECT created_at, task_id, record FROM tasks WHERE state = ?1 \
             AND json_extract(record, '$.meta.resubmittable') = 1 \
             AND json_extract(record, '$.resubmitted_as') IS NULL",
            TaskState::Failed.as_str(),
        )?;
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, t)| t).collect())
    }

    /// As [`Self::query_tasks`], for `created_at, task_id, record`.
    fn query_tasks_with_key(&self, sql: &str, p: &str) -> Result<Vec<KeyedTask>, StoreError> {
        let rows: Vec<((i64, String), String)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(sql)?;
            stmt.query_map([p], |r| {
                Ok((
                    (r.get::<_, i64>(0)?, r.get::<_, String>(1)?),
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (k, rec) in rows {
            match serde_json::from_str(&rec) {
                Ok(t) => out.push((k, t)),
                Err(e) => self.skip_row("task", &k.1, rec.len(), &parse_fault(&e)),
            }
        }
        Ok(out)
    }

    /// Ended tasks of `grant_id` in runtime context `runtime_context_id`
    /// whose runtime turn might still run (#449): a cancel not finished
    /// (`cancel_pending`), or ended with `runtime_may_continue: true`, and
    /// not seen settled since (`turn_settled`). Oldest first. Filtered in
    /// SQLite; a record that does not parse is left out
    /// ([`Self::skip_row`]).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn unsettled_ended_tasks(
        &self,
        grant_id: &Uuid7,
        runtime_context_id: &str,
    ) -> Result<Vec<TaskRecord>, StoreError> {
        self.query_tasks(
            UNSETTLED_ENDED_SQL,
            params![grant_id.as_str(), runtime_context_id],
        )
    }

    /// Tasks of any grant that ended at or after `since` whose runtime
    /// turn might still run, as [`Self::unsettled_ended_tasks`] reads them
    /// (M2-06: the Mode 2 handover waits for them). Oldest first.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn unsettled_ended_since(&self, since: Timestamp) -> Result<Vec<TaskRecord>, StoreError> {
        self.query_tasks(
            "SELECT task_id, record FROM tasks
             WHERE terminal_at IS NOT NULL AND terminal_at >= ?1 AND json_valid(record)
               AND (json_extract(record, '$.cancel_pending') = 1
                    OR json_extract(record, '$.meta.runtime_may_continue') = 1)
               AND json_extract(record, '$.turn_settled') IS NOT 1
             ORDER BY created_at, task_id",
            params![since.unix_millis()],
        )
    }

    /// Whether a task of `requester` other than `except` ended at or after
    /// `since` with the typed reason `reason` (its `reason` code in the
    /// task's metadata): the rule that traces a starter task's
    /// `interrupted`, `runtime_not_ready` or `runtime_rate_limited` end to
    /// its requester's own tasks (12Q-P-14b). Typed codes only.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn requester_ended_with_since(
        &self,
        requester: &DeviceId,
        reason: &str,
        since: Timestamp,
        except: &str,
    ) -> Result<bool, StoreError> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM tasks
                 WHERE requester = ?1 AND task_id != ?2
                   AND terminal_at IS NOT NULL AND terminal_at >= ?3
                   AND json_valid(record)
                   AND json_extract(record, '$.meta.reason') = ?4
                 LIMIT 1",
                params![requester.as_str(), except, since.unix_millis(), reason],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Whether runtime context `runtime_context_id` of `grant_id` was left
    /// for good (#449): with `lost_turns` (a runtime where a lost turn
    /// blocks its context), a task there ended `interrupted` after it may
    /// have reached the runtime (A's context was moved off it then); or a
    /// task there was abandoned after its turn was never seen to end
    /// (`context_abandoned`).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn runtime_context_left(
        &self,
        grant_id: &Uuid7,
        runtime_context_id: &str,
        lost_turns: bool,
    ) -> Result<bool, StoreError> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                RUNTIME_CONTEXT_LEFT_SQL,
                params![grant_id.as_str(), runtime_context_id, lost_turns],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Every non-terminal task.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn open_tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        self.tasks_in_states(&OPEN_STATES)
    }

    /// Non-terminal tasks under a grant.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn open_tasks_for_grant(&self, grant_id: &Uuid7) -> Result<Vec<TaskRecord>, StoreError> {
        Ok(self
            .open_tasks()?
            .into_iter()
            .filter(|t| &t.grant_id == grant_id)
            .collect())
    }

    /// Tasks that ended at or after `since`, the most recently ended first,
    /// at most `limit` (B's activity view, #388).
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn ended_tasks(&self, since: Timestamp, limit: u32) -> Result<Vec<TaskRecord>, StoreError> {
        self.query_tasks(
            "SELECT task_id, record FROM tasks WHERE terminal_at IS NOT NULL AND terminal_at >= ?1
             ORDER BY terminal_at DESC, task_id DESC LIMIT ?2",
            params![since.unix_millis(), limit],
        )
    }

    /// A's tasks, newest first, optionally filtered.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn list_tasks(
        &self,
        requester: &DeviceId,
        context_id: Option<&str>,
        state: Option<TaskState>,
        limit: u32,
    ) -> Result<Vec<TaskRecord>, StoreError> {
        self.list_tasks_after(requester, context_id, state, None, limit)
    }

    /// [`Self::list_tasks`], starting after the task `after` in that order
    /// (a page token). A task that is not `requester`'s, or no longer
    /// stored, lists nothing.
    ///
    /// # Errors
    ///
    /// SQLite errors. A record that does not parse is left out and reported.
    pub fn list_tasks_after(
        &self,
        requester: &DeviceId,
        context_id: Option<&str>,
        state: Option<TaskState>,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<TaskRecord>, StoreError> {
        self.query_tasks(
            "SELECT task_id, record FROM tasks WHERE requester = ?1
               AND (?2 IS NULL OR context_id = ?2) AND (?3 IS NULL OR state = ?3)
               AND (?5 IS NULL OR (created_at, task_id) <
                    (SELECT created_at, task_id FROM tasks WHERE task_id = ?5 AND requester = ?1))
             ORDER BY created_at DESC, task_id DESC LIMIT ?4",
            params![
                requester.as_str(),
                context_id,
                state.map(TaskState::as_str),
                limit,
                after
            ],
        )
    }

    /// The tasks `sql` selects as `task_id, record`, without the records
    /// that do not parse ([`Self::skip_row`]).
    fn query_tasks(
        &self,
        sql: &str,
        p: impl rusqlite::Params,
    ) -> Result<Vec<TaskRecord>, StoreError> {
        let rows: Vec<(String, String)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(sql)?;
            stmt.query_map(p, |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        Ok(self.parsed_tasks(rows))
    }

    /// The A2A events recorded for a task, in order.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt row.
    pub fn task_events(&self, task_id: &str) -> Result<Vec<StreamResponse>, StoreError> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT event FROM task_events WHERE task_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map([task_id], |r| r.get::<_, String>(0))?;
        rows.map(|r| serde_json::from_str(&r?).map_err(corrupt))
            .collect()
    }

    /// Payloads not yet handed to the outbox, in order.
    ///
    /// # Errors
    ///
    /// SQLite errors or a corrupt row.
    ///
    /// A row that does not parse can never be sent: it is logged (its
    /// position, size and the kind and place of the parse error, never its
    /// content) and deleted, so it cannot hold up the rows behind it. On a
    /// read-only open it is only left out. A payload kind that a newer build
    /// added without a schema change is such a row for an older build, so a
    /// downgrade deletes those payloads.
    pub fn pending_outbound(&self) -> Result<Vec<OutboxMessage>, StoreError> {
        let conn = self.lock();
        let rows: Vec<(i64, String)> = {
            let mut stmt = conn.prepare("SELECT seq, message FROM outbox ORDER BY seq")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (seq, message) in rows {
            match serde_json::from_str(&message) {
                Ok(m) => out.push(m),
                Err(e) => {
                    // Not `e` itself: serde_json's message can quote values.
                    batonly_core::elog!(
                        "batonly-connector: outbox row {seq} ({} bytes) does not parse ({:?} error at line {}, column {}); dropped",
                        message.len(),
                        e.classify(),
                        e.line(),
                        e.column()
                    );
                    let read_only = conn.is_readonly(rusqlite::MAIN_DB).unwrap_or(true);
                    if !read_only && self.alive().is_ok() {
                        conn.execute("DELETE FROM outbox WHERE seq = ?1", [seq])?;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Put `msg` in place of the queued payload with the same ID, keeping
    /// its place in the queue (a stand-in for a payload that can never be
    /// sent).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn replace_outbound(&self, msg: &OutboxMessage) -> Result<(), StoreError> {
        self.alive()?;
        self.lock().execute(
            "UPDATE outbox SET message = ?2 WHERE id = ?1",
            params![msg.id, serde_json::to_string(msg).map_err(corrupt)?],
        )?;
        Ok(())
    }

    /// The outbox accepted a payload: forget it (its content lives on in the
    /// task record as long as retention allows).
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn mark_sent(&self, id: &str) -> Result<(), StoreError> {
        self.alive()?;
        self.lock()
            .execute("DELETE FROM outbox WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Delete tasks that ended more than [`RETENTION_S`] before `now`, with
    /// their events, and the runtime context mapping of a context none of
    /// whose tasks is left; return the tasks so the caller can delete their
    /// blobs. The audit log keeps its entries (O17). A later task in such a
    /// context gets a new runtime context.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn purge_expired(&self, now: Timestamp) -> Result<Vec<TaskRecord>, StoreError> {
        self.alive()?;
        if self.checkpoint_owed.load(Ordering::SeqCst) {
            self.finish_owed_checkpoint();
        }
        let cutoff = now.plus_seconds(-RETENTION_S).unix_millis();
        let rejected_cutoff = now.plus_seconds(-REJECTED_RETENTION_S).unix_millis();
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        // A record that does not parse is deleted with the rest (its
        // blobs are left to the blob sweep): it must not keep every other
        // task from being purged.
        let gone: Vec<TaskRecord> = {
            let mut stmt = tx.prepare(
                "SELECT task_id, record FROM tasks WHERE terminal_at IS NOT NULL
                   AND (terminal_at < ?1 OR (state = ?2 AND terminal_at < ?3))",
            )?;
            let rows: Vec<(String, String)> = stmt
                .query_map(
                    params![cutoff, TaskState::Rejected.as_str(), rejected_cutoff],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
                .collect::<Result<_, _>>()?;
            self.parsed_tasks(rows)
        };
        // The contexts of those tasks, whose runtime context mapping goes
        // with the context's last task (audit CN-09).
        let contexts: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT grant_id, context_id FROM tasks WHERE terminal_at IS NOT NULL
                   AND (terminal_at < ?1 OR (state = ?2 AND terminal_at < ?3))",
            )?;
            stmt.query_map(
                params![cutoff, TaskState::Rejected.as_str(), rejected_cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<Result<_, _>>()?
        };
        starter::purge_in(
            &tx,
            "terminal_at IS NOT NULL AND (terminal_at < ?1 OR (state = ?2 AND terminal_at < ?3))",
            &[&cutoff, &TaskState::Rejected.as_str(), &rejected_cutoff],
            now,
        )?;
        let mut deleted = tx.execute(
            "DELETE FROM tasks WHERE terminal_at IS NOT NULL
               AND (terminal_at < ?1 OR (state = ?2 AND terminal_at < ?3))",
            params![cutoff, TaskState::Rejected.as_str(), rejected_cutoff],
        )?;
        // What an unpair left (a task that was still running, a stop not
        // finished) goes as soon as it can: once a minute at most, counted on
        // the monotonic clock (the wall clock may go back).
        let due = {
            let mut last = self
                .last_ended_erase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let due = last.is_none_or(|t| t.elapsed() >= ENDED_ERASE_EVERY);
            if due {
                *last = Some(std::time::Instant::now());
            }
            due
        };
        if due {
            // Their wire rows were found at the unpair (`take_erased_for`,
            // `running_linked_tasks`); nothing is looked up again here.
            deleted += erase_ended_requesters_tasks_in(&tx, now)?.0;
        }
        for (grant_id, context_id) in contexts {
            tx.execute(
                "DELETE FROM contexts WHERE grant_id = ?1 AND context_id = ?2
                   AND NOT EXISTS (SELECT 1 FROM tasks WHERE grant_id = ?1 AND context_id = ?2)",
                params![grant_id, context_id],
            )?;
        }
        tx.commit()?;
        // The log still holds the text of what was just deleted (#597, S-1).
        if deleted > 0 {
            self.truncate_after_erase(&conn);
        }
        Ok(gone)
    }
}

impl TaskStore {
    /// Remember the tasks an unpair's commit erased, for the wire store to find
    /// their rows at that unpair ([`Self::take_erased_for`]).
    pub(crate) fn note_erased(&self, tasks: Vec<ErasedTask>) {
        if !tasks.is_empty() {
            let at = std::time::Instant::now();
            self.erased_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(tasks.into_iter().map(|t| (at, t)));
        }
    }

    /// The tasks erased for `device` since the last call, taken for the wire
    /// store to resolve their rows once, at the unpair, under the pairing
    /// lock (#597). Tasks of other devices stay queued.
    #[must_use]
    pub fn take_erased_for(&self, device: &str) -> Vec<ErasedTask> {
        let mut q = self
            .erased_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *q)
            .into_iter()
            .partition(|(_, t)| t.device == device);
        *q = rest;
        mine.into_iter().map(|(_, t)| t).collect()
    }

    /// Drop the queued tasks older than `age`: their unpair never looked
    /// their wire rows up, and nothing may later (a fresh look-up could match
    /// another pairing's rows); those rows go with the hourly prune.
    pub fn discard_stale_erased(&self, age: std::time::Duration) -> usize {
        let mut q = self
            .erased_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = q.len();
        q.retain(|(at, _)| at.elapsed() < age);
        before - q.len()
    }

    /// The tasks of `device` that are linked to an ended requester's own
    /// copies and still running: the unpair cancels them, and their wire rows
    /// are found with the erased ones, at the unpair (#597). Read only.
    ///
    /// # Errors
    ///
    /// SQLite errors.
    pub fn running_linked_tasks(&self, device: &str) -> Result<Vec<ErasedTask>, StoreError> {
        let running = ENDED_REQUESTER_TASKS.replacen(
            "terminal_at IS NOT NULL AND",
            "terminal_at IS NULL AND",
            1,
        );
        let conn = self.lock();
        let mut st = conn.prepare(&format!(
            "SELECT task_id, requester, message_id, record FROM tasks
             WHERE requester = ?1 AND {running}"
        ))?;
        let rows = st
            .query_map([device], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(t, d, m, r)| erased_task(t, d, m, &r))
            .collect())
    }

    /// A purge's log truncation that a reader held up, tried again.
    fn finish_owed_checkpoint(&self) {
        let conn = self.lock();
        if checkpoint_truncate_logged(&conn, "task store") {
            self.checkpoint_owed.store(false, Ordering::SeqCst);
            persist_owed(&conn, false);
        }
    }

    /// After a commit that deleted a requester's text: truncate the log, or
    /// owe it (logged) to the next sweep.
    pub(crate) fn truncate_after_erase(&self, conn: &Connection) {
        let done = checkpoint_truncate_logged(conn, "task store");
        if self.checkpoint_owed.swap(!done, Ordering::SeqCst) == done {
            persist_owed(conn, !done);
        }
    }

    /// Let the sweep's once-a-minute look for ended requesters' tasks come
    /// due, as if `by` of real time had passed. For tests.
    #[cfg(test)]
    pub(crate) fn age_ended_erase_throttle(&self, by: std::time::Duration) {
        let mut last = self
            .last_ended_erase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *last = last.and_then(|t| t.checked_sub(by));
    }

    /// Whether a log truncation after an erase is still owed (a reader held
    /// the log). For tests and `doctor`.
    #[must_use]
    pub fn checkpoint_is_owed(&self) -> bool {
        self.checkpoint_owed.load(Ordering::SeqCst)
    }
}

/// The finished tasks of a requester that has ended (none of its devices maps
/// any more) and that are linked to one of *its own* copies, exactly: the
/// task's grant is a grant of the copy, or its runtime context is one the copy
/// minted (live or left). Grant IDs and runtime contexts are never shared
/// between requesters, so a device ID that maps to another requester later
/// (a re-pair of the same key) links nothing: no device ID and no time is
/// read. A record that does not parse links by its grant only.
///
/// Also every finished task created on a grant whose friend's words were
/// erased, up to that erase (`erased_grants`, C16 #1417): a friend without a
/// copy (the first OpenClaw friend), and the tasks of a friend's earlier
/// copy. Grant IDs are never shared between friends either. What neither
/// covers (Mode 3 tasks, an own device's) is left to the 30-day sweep (#597).
const ENDED_REQUESTER_TASKS: &str = "terminal_at IS NOT NULL AND (EXISTS (
    SELECT 1 FROM erased_grants e
    WHERE e.grant_id = tasks.grant_id AND tasks.created_at <= e.at) OR EXISTS (
    SELECT 1 FROM instances i
    WHERE i.requester_id IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM requester_devices c
                      WHERE c.requester_id = i.requester_id AND c.until_at IS NULL)
      AND (i.grant_id = tasks.grant_id
           OR CASE WHEN json_valid(tasks.record)
                   THEN json_extract(tasks.record, '$.runtime.context_id') END
              IN (SELECT ic.runtime_context_id FROM instance_contexts ic
                  WHERE ic.instance_id = i.instance_id AND ic.runtime_context_id IS NOT NULL))))";

/// The wire store's view of a task: its device, ID and message IDs.
fn erased_task(task_id: String, device: String, message: String, record: &str) -> ErasedTask {
    let mut message_ids = vec![message];
    if let Ok(v) = serde_json::from_str::<Value>(record) {
        for m in v
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = m.get("messageId").and_then(Value::as_str) {
                message_ids.push(id.to_owned());
            }
        }
    }
    message_ids.sort();
    message_ids.dedup();
    ErasedTask {
        device,
        task_id,
        message_ids,
    }
}

/// How often the sweep looks for the tasks of ended requesters.
const ENDED_ERASE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// A task an unpair erased: its requester's device, its ID and the IDs of its
/// messages (which the requester chose, so they only mean something with the
/// device). The wire store finds the rows that belong to it by these (#597).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasedTask {
    /// The device the task came from.
    pub device: String,
    /// The task ID.
    pub task_id: String,
    /// The IDs of the task's messages.
    pub message_ids: Vec<String>,
}

/// A stop or a settlement the orchestrator still has to finish from the
/// task's record (`finish_pending_cancels`, the resumed revocation,
/// `unsettled_ended_tasks`): such a row stays, with its text removed, until
/// that is done (#597, S-5).
const STILL_NEEDED: &str = "(json_valid(record) AND (
    IFNULL(json_extract(record, '$.cancel_pending') = 1, 0)
    OR (IFNULL(json_extract(record, '$.meta.runtime_may_continue') = 1, 0)
        AND json_extract(record, '$.turn_settled') IS NOT 1)))";

/// Inside `tx`: erase what the requesters that have ended sent and were
/// answered (their finished tasks, with events, queued messages and starter
/// units), and take the text out of those rows an unfinished stop still needs
/// (they go on a later sweep). A's text is not kept for the retention period
/// after an unpair (#597). Returns how many rows were deleted or scrubbed, and
/// the task and message IDs of every task it found, for the wire store.
pub(crate) fn erase_ended_requesters_tasks_in(
    tx: &rusqlite::Transaction<'_>,
    now: Timestamp,
) -> Result<(usize, Vec<ErasedTask>), StoreError> {
    let mut ids = Vec::new();
    {
        let mut st = tx.prepare(&format!(
            "SELECT task_id, requester, message_id, record FROM tasks WHERE {ENDED_REQUESTER_TASKS}"
        ))?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (task_id, device, message, record) = row?;
            ids.push(erased_task(task_id, device, message, &record));
        }
    }
    let gone = format!("{ENDED_REQUESTER_TASKS} AND NOT ({STILL_NEEDED})");
    starter::purge_in(tx, &gone, &[], now)?;
    let contexts: Vec<(String, String)> = {
        let mut st = tx.prepare(&format!(
            "SELECT DISTINCT grant_id, context_id FROM tasks WHERE {gone}"
        ))?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    // Messages still queued for A about those tasks: A is gone.
    let queued = tx.execute(
        &format!("DELETE FROM outbox WHERE task_id IN (SELECT task_id FROM tasks WHERE {gone})"),
        [],
    )?;
    let mut n = queued + tx.execute(&format!("DELETE FROM tasks WHERE {gone}"), [])?;
    for (grant_id, context_id) in contexts {
        tx.execute(
            "DELETE FROM contexts WHERE grant_id = ?1 AND context_id = ?2
               AND NOT EXISTS (SELECT 1 FROM tasks WHERE grant_id = ?1 AND context_id = ?2)",
            params![grant_id, context_id],
        )?;
    }
    let kept = format!(
        "{ENDED_REQUESTER_TASKS} AND {STILL_NEEDED}
        AND (json_array_length(record, '$.messages') > 0
             OR json_extract(record, '$.status_message') IS NOT NULL)"
    );
    tx.execute(
        &format!(
            "DELETE FROM task_events WHERE task_id IN (SELECT task_id FROM tasks WHERE {kept})"
        ),
        [],
    )?;
    n += tx.execute(
        &format!(
            "UPDATE tasks SET record = json_remove(
                 json_set(record, '$.messages', json('[]'), '$.artifacts', json('[]'),
                          '$.partial_artifacts', json('[]'), '$.attachments', json('[]'),
                          '$.result_blobs', json('[]')),
                 '$.status_message', '$.agent_question', '$.runtime_request')
             WHERE {kept}"
        ),
        [],
    )?;
    Ok((n, ids))
}

fn put_grant_in(conn: &Connection, grant: &Grant) -> Result<bool, StoreError> {
    // The ID of the connector audit file is never a grant's.
    if grant.grant_id.as_str() == crate::audit::CONNECTOR_LOG_ID {
        return Err(StoreError::Corrupt(
            "a grant cannot have the connector audit file's ID".to_owned(),
        ));
    }
    let doc = serde_json::to_string(&grant.to_value()).map_err(corrupt)?;
    let status = serde_json::to_value(grant.status).map_err(corrupt)?;
    let n = conn.execute(
        "INSERT INTO grants (grant_id, revision, status, doc) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (grant_id) DO UPDATE SET revision = ?2, status = ?3, doc = ?4
         WHERE excluded.revision > grants.revision",
        params![
            grant.grant_id.as_str(),
            i64::try_from(grant.revision).map_err(corrupt)?,
            status.as_str().unwrap_or_default(),
            doc
        ],
    )?;
    Ok(n > 0)
}

/// A task with its `(created_at, task_id)` sort key.
type KeyedTask = ((i64, String), TaskRecord);

fn read_task(tx: &Transaction<'_>, task_id: &str) -> Result<Option<TaskRecord>, StoreError> {
    let rec: Option<String> = tx
        .query_row(
            "SELECT record FROM tasks WHERE task_id = ?1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?;
    rec.map(|r| serde_json::from_str(&r).map_err(corrupt))
        .transpose()
}

fn insert_row(tx: &Transaction<'_>, task: &TaskRecord) -> Result<(), StoreError> {
    let rec = if task.admission_seq == 0 {
        let mut v = serde_json::to_value(task).map_err(corrupt)?;
        v["admission_seq"] = next_admission_seq(tx)?.into();
        v.to_string()
    } else {
        serde_json::to_string(task).map_err(corrupt)?
    };
    let r = tx.execute(
        "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                            created_at, updated_at, terminal_at, record)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            task.task_id,
            task.requester.as_str(),
            task.message_id,
            task.grant_id.as_str(),
            task.context_id,
            state_str(task.state),
            task.created_at.unix_millis(),
            task.updated_at.unix_millis(),
            task.terminal_at.map(Timestamp::unix_millis),
            rec
        ],
    );
    match r {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(StoreError::Duplicate)
        }
        r => {
            r?;
            starter::apply_write(tx, None, task)
        }
    }
}

fn update_row(tx: &Transaction<'_>, task: &TaskRecord) -> Result<(), StoreError> {
    // The state the row had, for the starter ledger's derivation.
    let old: Option<(String, bool)> = tx
        .query_row(
            "SELECT state,
                    COALESCE(CASE WHEN json_valid(record)
                                  THEN json_extract(record, '$.mid_task_approval') = 1
                                    OR json_extract(record, '$.answer_approval') = 1
                             END, 0)
               FROM tasks WHERE task_id = ?1",
            [&task.task_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)),
        )
        .optional()?;
    let rec = serde_json::to_string(task).map_err(corrupt)?;
    tx.execute(
        "UPDATE tasks SET state = ?2, updated_at = ?3, terminal_at = ?4, record = ?5
         WHERE task_id = ?1",
        params![
            task.task_id,
            state_str(task.state),
            task.updated_at.unix_millis(),
            task.terminal_at.map(Timestamp::unix_millis),
            rec
        ],
    )?;
    // What B was shown for an approval is kept only while it waits.
    if task.state != TaskState::AuthRequired {
        tx.execute(
            "DELETE FROM approval_files WHERE task_id = ?1",
            params![task.task_id],
        )?;
    }
    if let Some((old, approving)) = old {
        let state = TaskState::ALL
            .iter()
            .copied()
            .find(|s| s.as_str() == old)
            .ok_or_else(|| corrupt("unknown task state"))?;
        // From the OLD record: the new one may have cleared the flags.
        let ran = matches!(state, TaskState::Working | TaskState::InputRequired)
            || (state == TaskState::AuthRequired && approving);
        starter::apply_write(tx, Some(starter::Prior { state, ran }), task)?;
    }
    Ok(())
}

fn write_outbound(
    tx: &Transaction<'_>,
    task_id: Option<&str>,
    now: Timestamp,
    out: &[OutboxMessage],
) -> Result<(), StoreError> {
    for m in out {
        tx.execute(
            "INSERT INTO outbox (id, task_id, message, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                m.id,
                task_id,
                serde_json::to_string(m).map_err(corrupt)?,
                now.unix_millis()
            ],
        )?;
        if let (Some(t), Outbound::Event { event }) = (task_id, &m.payload) {
            tx.execute(
                "INSERT INTO task_events (task_id, ts, event) VALUES (?1, ?2, ?3)",
                params![
                    t,
                    now.unix_millis(),
                    serde_json::to_string(event).map_err(corrupt)?
                ],
            )?;
        }
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
    if version > known {
        return Err(StoreError::TooNew(version));
    }
    for (i, sql) in MIGRATIONS
        .iter()
        .enumerate()
        .skip(usize::try_from(version).unwrap_or(0))
    {
        // Under the write lock, read the version again: another process may
        // have applied this step meanwhile, and a step must never run twice
        // (#278).
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if now > known {
            return Err(StoreError::TooNew(now));
        }
        if now > i64::try_from(i).unwrap_or(i64::MAX) {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.pragma_update(
            None,
            "user_version",
            i64::try_from(i + 1).unwrap_or(i64::MAX),
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// The next admission number (`TaskRecord::admission_seq`), from 1.
fn next_admission_seq(tx: &Transaction<'_>) -> Result<u64, StoreError> {
    let v: i64 = tx.query_row(
        "INSERT INTO counters (name, value) VALUES ('admission', 1)
         ON CONFLICT (name) DO UPDATE SET value = value + 1
         RETURNING value",
        [],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(v).unwrap_or(0))
}

/// Move A's `context_id` under `grant_id` to runtime context `fresh` if it
/// maps to `from` (or to nothing yet); returns the one it maps to now.
fn rotate_context_in(
    conn: &rusqlite::Connection,
    grant_id: &Uuid7,
    context_id: &str,
    from: &str,
    fresh: &str,
) -> Result<String, StoreError> {
    conn.execute(
        "UPDATE contexts SET runtime_context_id = ?1, unapproved = 0 \
         WHERE grant_id = ?2 AND context_id = ?3 AND runtime_context_id = ?4",
        params![fresh, grant_id.as_str(), context_id, from],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO contexts (grant_id, context_id, runtime_context_id) \
         VALUES (?1, ?2, ?3)",
        params![grant_id.as_str(), context_id, fresh],
    )?;
    Ok(conn.query_row(
        "SELECT runtime_context_id FROM contexts WHERE grant_id = ?1 AND context_id = ?2",
        params![grant_id.as_str(), context_id],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_grant_with_the_connector_audit_files_id_is_refused() {
        let s = TaskStore::open_in_memory().unwrap();
        let mut g = example_grant();
        g.grant_id = crate::audit::CONNECTOR_LOG_ID.parse().unwrap();
        assert!(s.put_grant(&g).is_err());
        assert!(s.grants().unwrap().iter().all(|x| x.grant_id != g.grant_id));
    }

    #[test]
    fn a_read_only_open_never_migrates_and_wants_this_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.sqlite");
        assert!(TaskStore::open_read_only(&path).is_err(), "never created");
        assert!(!path.exists());
        drop(TaskStore::open(&path).unwrap());
        assert!(
            TaskStore::open_read_only(&path)
                .unwrap()
                .open_tasks()
                .unwrap()
                .is_empty()
        );
        let known = i64::try_from(MIGRATIONS.len()).unwrap();
        for (v, older) in [(known - 1, true), (known + 1, false)] {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", v).unwrap();
            drop(c);
            match TaskStore::open_read_only(&path) {
                Err(StoreError::TooOld(x)) if older => assert_eq!(x, v),
                Err(StoreError::TooNew(x)) if !older => assert_eq!(x, v),
                other => panic!("{v}: {:?}", other.err()),
            }
            let c = Connection::open(&path).unwrap();
            let now: i64 = c
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(now, v, "not migrated");
        }
    }
    use batonly_core::a2a::{Part, Role, TaskStatus, TaskStatusUpdateEvent};

    fn requester() -> DeviceId {
        "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4"
            .parse()
            .unwrap()
    }

    pub(crate) fn record(task_id: &str, message_id: &str, state: TaskState) -> TaskRecord {
        let now = Timestamp::from_unix_seconds(1_000_000);
        TaskRecord {
            task_id: task_id.into(),
            requester: requester(),
            context_id: "ctx".into(),
            message_id: message_id.into(),
            grant_id: "019a7a3e-4000-7000-8000-000000000001".parse().unwrap(),
            grant_revision: 3,
            agent_id: "research".into(),
            skill_id: None,
            mode: Mode::BHosts,
            caps: Caps::default(),
            consumption: Consumption::default(),
            started_at: None,
            attempt: 1,
            resubmit_of: None,
            resubmitted_as: None,
            state,
            meta: Map::new(),
            status_message: None,
            status_at: now,
            runtime: RuntimeBinding {
                kind: "fake".into(),
                version: "0".into(),
                context_id: "rctx".into(),
                handle: None,
                session_key: None,
                submit_started: false,
                box_probe_failed: false,
            },
            messages: vec![Message {
                message_id: message_id.into(),
                context_id: Some("ctx".into()),
                task_id: None,
                role: Role::User,
                parts: vec![Part::text("hi")],
                metadata: None,
                extensions: vec![],
                reference_task_ids: vec![],
            }],
            attachments: vec![],
            credential: None,
            accepted_output_modes: vec![],
            approval_deadline: None,
            mid_task_approval: false,
            approves_input: false,
            answer_approval: false,
            answer_in_unapproved_task: false,
            agent_question: None,
            runtime_request: None,
            context_restarted: false,
            input_since: None,
            partial_artifacts: vec![],
            artifacts: vec![],
            result_blobs: vec![],
            created_at: now,
            updated_at: now,
            terminal_at: state.is_terminal().then_some(now),
            cancel_pending: false,
            cancel_answer: None,
            start_failures: 0,
            auto_resubmit_due: false,
            connector_resubmission: false,
            key_wait: None,
            start_after: None,
            waiting_since: None,
            waiting_behind: None,
            waiting_first_since: None,
            context_abandoned: false,
            admission_seq: 0,
            turn_settled: false,
            renewal_deadline: None,
            mode3: None,
            starter: None,
            upstream_failure: None,
            reply_withheld: false,
            reply_would_withhold: false,
            reply_withheld_class: None,
            card_id: None,
            version: None,
            web_pages: None,
        }
    }

    fn event(task_id: &str, state: TaskState) -> OutboxMessage {
        OutboxMessage {
            id: crate::ids::new_id(),
            recipient: requester(),
            reply_to: None,
            payload: Outbound::Event {
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: task_id.into(),
                    context_id: "ctx".into(),
                    status: TaskStatus {
                        state,
                        message: None,
                        timestamp: None,
                    },
                    metadata: None,
                }),
            },
        }
    }

    #[test]
    fn a_replaced_payload_keeps_its_place_in_the_queue() {
        let s = TaskStore::open_in_memory().unwrap();
        let (a, b, c) = (
            event("t1", TaskState::Working),
            event("t1", TaskState::Completed),
            event("t2", TaskState::Working),
        );
        s.enqueue(Timestamp::now(), &[a.clone(), b.clone(), c.clone()])
            .unwrap();
        let mut b2 = event("t1", TaskState::Failed);
        b2.id.clone_from(&b.id);
        s.replace_outbound(&b2).unwrap();
        assert_eq!(s.pending_outbound().unwrap(), [a, b2, c]);
    }

    #[test]
    fn a_queued_row_that_does_not_parse_is_dropped_and_the_rest_go_on() {
        let s = TaskStore::open_in_memory().unwrap();
        let a = event("t1", TaskState::Working);
        s.enqueue(Timestamp::now(), std::slice::from_ref(&a))
            .unwrap();
        s.lock()
            .execute(
                "INSERT INTO outbox (id, message, created_at) VALUES ('x', '{', 0)",
                [],
            )
            .unwrap();
        let b = event("t1", TaskState::Completed);
        s.enqueue(Timestamp::now(), std::slice::from_ref(&b))
            .unwrap();
        assert_eq!(s.pending_outbound().unwrap(), [a, b]);
        let left: i64 = s
            .lock()
            .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2);
    }

    #[test]
    fn migrates_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        {
            let s = TaskStore::open(&path).unwrap();
            assert_eq!(s.schema_version().unwrap(), 14);
            s.insert_task(&record("t1", "m1", TaskState::Working), &[])
                .unwrap();
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        assert_eq!(s.task("t1").unwrap().unwrap().state, TaskState::Working);
    }

    #[test]
    fn migrates_a_version_1_database_with_data() {
        // A database as the first release wrote it: schema 1 only, and a
        // record without the fields added since.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(MIGRATIONS[0]).unwrap();
            c.pragma_update(None, "user_version", 1).unwrap();
            let mut v = serde_json::to_value(record("old", "m-old", TaskState::Working)).unwrap();
            let o = v.as_object_mut().unwrap();
            o.remove("cancel_pending");
            o.remove("start_failures");
            o["runtime"]
                .as_object_mut()
                .unwrap()
                .remove("submit_started");
            c.execute(
                "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                                    created_at, updated_at, terminal_at, record)
                 VALUES ('old', ?1, 'm-old', '019a7a3e-4000-7000-8000-000000000001', 'ctx',
                         'TASK_STATE_WORKING', 0, 0, NULL, ?2)",
                params![requester().as_str(), v.to_string()],
            )
            .unwrap();
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        let t = s.task("old").unwrap().unwrap();
        assert_eq!(t.state, TaskState::Working);
        assert!(!t.runtime.submit_started && !t.cancel_pending);
        assert_eq!(t.start_failures, 0);
        assert!(s.pending_revocations().unwrap().is_empty());
        assert_eq!(s.open_tasks().unwrap().len(), 1);
    }

    /// #449: a version 6 database (audit CN-05/CN-10's revocation progress
    /// and `set_aside`) takes migration 7, the admission counter: what
    /// version 6 stored is kept, its tasks keep number 0 (earlier than any
    /// new one), and new tasks are numbered from 1, in order.
    /// Audit CN-09: migration 9 indexes tasks by context and deletes, once,
    /// the runtime mappings of contexts with no task left.
    #[test]
    fn migration_9_drops_orphaned_context_mappings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let g = "019a7a3e-4000-7000-8000-000000000001";
        {
            let c = Connection::open(&path).unwrap();
            for m in &MIGRATIONS[..8] {
                c.execute_batch(m).unwrap();
            }
            c.pragma_update(None, "user_version", 8).unwrap();
            let v = serde_json::to_value(record("live", "m-live", TaskState::Working)).unwrap();
            c.execute(
                "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                                    created_at, updated_at, terminal_at, record)
                 VALUES ('live', ?1, 'm-live', ?2, 'ctx-live', 'TASK_STATE_WORKING', 0, 0, NULL, ?3)",
                params![requester().as_str(), g, v.to_string()],
            )
            .unwrap();
            for (ctx, r) in [("ctx-live", "r1"), ("ctx-gone", "r2")] {
                c.execute(
                    "INSERT INTO contexts (grant_id, context_id, runtime_context_id) VALUES (?1, ?2, ?3)",
                    params![g, ctx, r],
                )
                .unwrap();
            }
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        let grant: Uuid7 = g.parse().unwrap();
        assert!(s.context_mapping(&grant, "ctx-live").unwrap().is_some());
        assert_eq!(s.context_mapping(&grant, "ctx-gone").unwrap(), None);
        let index: i64 = s
            .lock()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index'
                   AND name = 'tasks_grant_context'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
    }

    #[test]
    fn migrates_a_version_6_database_to_admission_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000002".parse().unwrap();
        {
            let c = Connection::open(&path).unwrap();
            // Up to migration 6 (pending revocation progress, set_aside).
            for m in &MIGRATIONS[..6] {
                c.execute_batch(m).unwrap();
            }
            c.pragma_update(None, "user_version", 6).unwrap();
            c.execute(
                "INSERT INTO pending_revocations (grant_id, reason, stopped, audit_failures)
                 VALUES (?1, 'revoked', 1, 2)",
                [g.as_str()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO set_aside (tbl, row_key, set_aside_at, doc)
                 VALUES ('grants', 'g-old', 0, '{')",
                [],
            )
            .unwrap();
            let v = serde_json::to_value(record("old", "m-old", TaskState::Working)).unwrap();
            assert!(v.get("admission_seq").is_none());
            c.execute(
                "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                                    created_at, updated_at, terminal_at, record)
                 VALUES ('old', ?1, 'm-old', '019a7a3e-4000-7000-8000-000000000001', 'ctx',
                         'TASK_STATE_WORKING', 0, 0, NULL, ?2)",
                params![requester().as_str(), v.to_string()],
            )
            .unwrap();
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        let index: i64 = s
            .lock()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index'
                   AND name = 'tasks_ended_by_runtime_context'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
        assert_eq!(
            s.revocation_progress(&g).unwrap(),
            Some(RevocationProgress {
                stopped: true,
                audit_failures: 2
            })
        );
        let kept: i64 = s
            .lock()
            .query_row("SELECT count(*) FROM set_aside", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 1);
        assert_eq!(s.task("old").unwrap().unwrap().admission_seq, 0);
        s.insert_task(&record("a", "m-a", TaskState::Submitted), &[])
            .unwrap();
        s.insert_task(&record("b", "m-b", TaskState::Submitted), &[])
            .unwrap();
        assert_eq!(s.task("a").unwrap().unwrap().admission_seq, 1);
        assert_eq!(s.task("b").unwrap().unwrap().admission_seq, 2);
        // A record that brings its number (a connector resubmission) keeps it.
        let mut c = record("c", "m-c", TaskState::Submitted);
        c.admission_seq = 1;
        s.insert_task(&c, &[]).unwrap();
        assert_eq!(s.task("c").unwrap().unwrap().admission_seq, 1);
        drop(s);
        // Reopened: the counter goes on.
        let s = TaskStore::open(&path).unwrap();
        s.insert_task(&record("d", "m-d", TaskState::Submitted), &[])
            .unwrap();
        assert_eq!(s.task("d").unwrap().unwrap().admission_seq, 3);
    }

    /// #425: a version 10 database with data takes migration 11 (requesters,
    /// instances, contexts keyed by instance): what version 10 stored is
    /// kept, the `contexts` table is unchanged, and the new tables work.
    #[test]
    fn migrates_a_version_10_database_to_instances() {
        use crate::instances::store::{CarriedSkills, InstanceRecord, InstanceState, Payer};
        use crate::instances::{InstanceId, RequesterId};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        {
            let c = Connection::open(&path).unwrap();
            for m in &MIGRATIONS[..10] {
                c.execute_batch(m).unwrap();
            }
            c.pragma_update(None, "user_version", 10).unwrap();
            let v = serde_json::to_value(record("old", "m-old", TaskState::Working)).unwrap();
            c.execute(
                "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                                    created_at, updated_at, terminal_at, record)
                 VALUES ('old', ?1, 'm-old', ?2, 'ctx', 'TASK_STATE_WORKING', 0, 0, NULL, ?3)",
                params![requester().as_str(), g.as_str(), v.to_string()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO contexts (grant_id, context_id, runtime_context_id, unapproved)
                 VALUES (?1, 'ctx', 'rt-1', 0)",
                [g.as_str()],
            )
            .unwrap();
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        assert_eq!(s.task("old").unwrap().unwrap().state, TaskState::Working);
        assert_eq!(
            s.runtime_context(&g, "ctx", || "minted".to_owned())
                .unwrap(),
            "rt-1",
            "contexts unchanged"
        );
        let now = Timestamp::from_unix_seconds(1_000);
        let rq = RequesterId::mint();
        s.insert_requester(&rq, &requester(), now).unwrap();
        assert_eq!(
            s.requester_for_device(&requester()).unwrap(),
            Some(rq.clone())
        );
        assert!(matches!(
            s.insert_requester(&RequesterId::mint(), &requester(), now),
            Err(StoreError::Duplicate)
        ));
        let rec = InstanceRecord::creating(
            InstanceId::mint(),
            rq.clone(),
            "research",
            g.clone(),
            Payer::Provider,
            CarriedSkills::default(),
            now,
        );
        assert!(s.insert_instance(&rec).unwrap());
        assert_eq!(s.instance(&rec.instance_id).unwrap().unwrap(), rec);
        // One unpurged copy per requester and agent.
        let second = InstanceRecord::creating(
            InstanceId::mint(),
            rq.clone(),
            "research",
            g,
            Payer::Provider,
            CarriedSkills::default(),
            now,
        );
        assert!(matches!(
            s.insert_instance(&second),
            Err(StoreError::Duplicate)
        ));
        assert_eq!(
            s.live_instance(&rq, "research").unwrap().unwrap().state,
            InstanceState::Creating
        );
        drop(s);
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 14);
        assert!(s.instance(&rec.instance_id).unwrap().is_some());
    }

    /// #449: the ended tasks whose turn might still run in one runtime
    /// context: a cancel not finished or `runtime_may_continue`, not yet
    /// seen settled, of that grant and runtime context only, oldest first.
    #[test]
    fn lists_the_ended_tasks_whose_turn_might_still_run() {
        let s = TaskStore::open_in_memory().unwrap();
        let ended = |id: &str, at: i64| {
            let mut t = record(id, &format!("m-{id}"), TaskState::Canceled);
            t.terminal_at = Some(Timestamp::from_unix_seconds(at));
            t.created_at = Timestamp::from_unix_seconds(at);
            t
        };
        let mut may_continue = ended("may-continue", 20);
        may_continue
            .meta
            .insert("runtime_may_continue".into(), Value::Bool(true));
        let mut cancel_pending = ended("cancel-pending", 10);
        cancel_pending.cancel_pending = true;
        let mut settled = ended("settled", 30);
        settled.cancel_pending = true;
        settled.turn_settled = true;
        let stopped = ended("stopped", 40);
        let mut elsewhere = ended("elsewhere", 50);
        elsewhere.cancel_pending = true;
        elsewhere.runtime.context_id = "other".into();
        let mut open = record("open", "m-open", TaskState::Working);
        open.cancel_pending = true;
        for t in [
            &may_continue,
            &cancel_pending,
            &settled,
            &stopped,
            &elsewhere,
            &open,
        ] {
            s.insert_task(t, &[]).unwrap();
        }
        let ids: Vec<String> = s
            .unsettled_ended_tasks(&may_continue.grant_id, "rctx")
            .unwrap()
            .into_iter()
            .map(|t| t.task_id)
            .collect();
        assert_eq!(ids, ["cancel-pending", "may-continue"]);
        let other: Uuid7 = "019a7a3e-4000-7000-8000-000000000009".parse().unwrap();
        assert!(s.unsettled_ended_tasks(&other, "rctx").unwrap().is_empty());
    }

    /// #449 review: a waiting task's per-tick queries read only its runtime
    /// context's ended rows, through the index migration 7 adds.
    #[test]
    fn the_ended_task_queries_use_the_runtime_context_index() {
        let s = TaskStore::open_in_memory().unwrap();
        let conn = s.lock();
        for (sql, args) in [(UNSETTLED_ENDED_SQL, 2), (RUNTIME_CONTEXT_LEFT_SQL, 3)] {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let p: [&dyn rusqlite::ToSql; 3] = [&"g", &"r", &true];
            let plan: Vec<String> = stmt
                .query_map(&p[..args], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                plan.iter()
                    .any(|p| p.contains("tasks_ended_by_runtime_context")),
                "{plan:?}"
            );
        }
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", 99).unwrap();
        }
        assert!(matches!(
            TaskStore::open(&path),
            Err(StoreError::TooNew(99))
        ));
    }

    #[test]
    fn duplicate_message_id_is_refused() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(&record("t1", "m1", TaskState::Submitted), &[])
            .unwrap();
        assert!(matches!(
            s.insert_task(&record("t2", "m1", TaskState::Submitted), &[]),
            Err(StoreError::Duplicate)
        ));
        assert_eq!(
            s.task_by_message(&requester(), "m1")
                .unwrap()
                .unwrap()
                .task_id,
            "t1"
        );
    }

    #[test]
    fn update_is_atomic_with_outbox_and_events() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(
            &record("t1", "m1", TaskState::Submitted),
            &[event("t1", TaskState::Submitted)],
        )
        .unwrap();
        let t = s
            .update_task("t1", |t| {
                t.state = TaskState::Working;
                Some(vec![event("t1", TaskState::Working)])
            })
            .unwrap()
            .unwrap();
        assert_eq!(t.state, TaskState::Working);
        assert_eq!(s.pending_outbound().unwrap().len(), 2);
        assert_eq!(s.task_events("t1").unwrap().len(), 2);
        // A declined update changes nothing.
        assert!(s.update_task("t1", |_| None).unwrap().is_none());
        assert!(s.update_task("nope", |_| Some(vec![])).unwrap().is_none());
        let first = s.pending_outbound().unwrap()[0].id.clone();
        s.mark_sent(&first).unwrap();
        assert_eq!(s.pending_outbound().unwrap().len(), 1);
    }

    #[test]
    fn uncommitted_change_is_lost_on_crash() {
        // A transaction dropped without commit (the process died mid-write)
        // leaves the previous checkpoint intact.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let s = TaskStore::open(&path).unwrap();
        s.insert_task(&record("t1", "m1", TaskState::Working), &[])
            .unwrap();
        {
            let mut conn = s.lock();
            let tx = conn.transaction().unwrap();
            tx.execute(
                "UPDATE tasks SET state = 'garbage' WHERE task_id = 't1'",
                [],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO outbox (id, message, created_at) VALUES ('x', '{', 0)",
                [],
            )
            .unwrap();
            drop(tx);
        }
        drop(s);
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(s.open_tasks().unwrap().len(), 1);
        assert!(s.pending_outbound().unwrap().is_empty());
    }

    #[test]
    fn lists_and_filters() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(&record("t1", "m1", TaskState::Working), &[])
            .unwrap();
        s.insert_task(&record("t2", "m2", TaskState::Completed), &[])
            .unwrap();
        assert_eq!(s.open_tasks().unwrap().len(), 1);
        assert_eq!(s.list_tasks(&requester(), None, None, 10).unwrap().len(), 2);
        assert_eq!(
            s.list_tasks(&requester(), Some("ctx"), Some(TaskState::Completed), 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            s.list_tasks(&requester(), Some("other"), None, 10)
                .unwrap()
                .is_empty()
        );
    }

    /// Audit CN-10: a task record that does not parse costs that task, not every
    /// query that meets it.
    #[test]
    fn a_task_record_that_does_not_parse_is_left_out_of_the_lists() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(&record("t1", "m1", TaskState::Working), &[])
            .unwrap();
        s.insert_task(&record("t2", "m2", TaskState::Working), &[])
            .unwrap();
        s.insert_task(&record("t3", "m3", TaskState::Completed), &[])
            .unwrap();
        s.insert_task(&record("t4", "m4", TaskState::Completed), &[])
            .unwrap();
        let changed = s
            .lock()
            .execute(
                "UPDATE tasks SET record = '{\"task_id\": 7' WHERE task_id IN ('t1', 't3')",
                [],
            )
            .unwrap();
        assert_eq!(changed, 2);
        let ids = |v: Vec<TaskRecord>| v.into_iter().map(|t| t.task_id).collect::<Vec<_>>();
        assert_eq!(ids(s.open_tasks().unwrap()), ["t2"]);
        assert_eq!(
            ids(s
                .tasks_in_states(&[TaskState::Working, TaskState::Completed])
                .unwrap()),
            ["t2", "t4"]
        );
        let ended = Timestamp::from_unix_seconds(1_000_000);
        assert_eq!(ids(s.ended_tasks(ended, 10).unwrap()), ["t4"]);
        assert_eq!(
            ids(s.list_tasks(&requester(), None, None, 10).unwrap()),
            ["t4", "t2"]
        );
        // The one read of that task still says what is wrong with it.
        assert!(matches!(s.task("t1"), Err(StoreError::Corrupt(_))));
        // Purging removes the unreadable record with the rest.
        let gone = s
            .purge_expired(ended.plus_seconds(RETENTION_S + 1))
            .unwrap();
        assert_eq!(ids(gone), ["t4"]);
        let left: i64 = s
            .lock()
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2, "t1 and t2 are still open");
    }

    #[test]
    fn purges_after_thirty_days() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(
            &record("t1", "m1", TaskState::Completed),
            &[event("t1", TaskState::Completed)],
        )
        .unwrap();
        s.insert_task(&record("t2", "m2", TaskState::Working), &[])
            .unwrap();
        let ended = Timestamp::from_unix_seconds(1_000_000);
        assert!(
            s.purge_expired(ended.plus_seconds(RETENTION_S))
                .unwrap()
                .is_empty()
        );
        let gone = s
            .purge_expired(ended.plus_seconds(RETENTION_S + 1))
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert!(s.task("t1").unwrap().is_none());
        assert!(s.task_events("t1").unwrap().is_empty());
        assert!(s.task("t2").unwrap().is_some());
    }

    /// Audit CN-09: a context's runtime mapping goes with its last task.
    #[test]
    fn a_contexts_mapping_is_purged_with_its_last_task() {
        let s = TaskStore::open_in_memory().unwrap();
        let grant: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        let mut done = record("t1", "m1", TaskState::Completed);
        let mut open = record("t2", "m2", TaskState::Working);
        let mut other = record("t3", "m3", TaskState::Completed);
        done.context_id = "ctx-a".into();
        open.context_id = "ctx-b".into();
        other.context_id = "ctx-b".into();
        for t in [&done, &open, &other] {
            s.insert_task(t, &[]).unwrap();
        }
        for (c, r) in [("ctx-a", "r-a"), ("ctx-b", "r-b"), ("ctx-c", "r-c")] {
            s.map_runtime_context(&grant, c, r, false).unwrap();
        }
        let ended = Timestamp::from_unix_seconds(1_000_000);
        let gone = s
            .purge_expired(ended.plus_seconds(RETENTION_S + 1))
            .unwrap();
        assert_eq!(gone.len(), 2);
        // ctx-a's only task is gone; ctx-b still has an open task; ctx-c
        // had none purged here, so it is left alone.
        assert_eq!(s.context_mapping(&grant, "ctx-a").unwrap(), None);
        assert!(s.context_mapping(&grant, "ctx-b").unwrap().is_some());
        assert!(s.context_mapping(&grant, "ctx-c").unwrap().is_some());
    }

    #[test]
    fn rejections_are_purged_after_a_day() {
        let s = TaskStore::open_in_memory().unwrap();
        s.insert_task(&record("r1", "m1", TaskState::Rejected), &[])
            .unwrap();
        s.insert_task(&record("c1", "m2", TaskState::Completed), &[])
            .unwrap();
        let ended = Timestamp::from_unix_seconds(1_000_000);
        let gone = s
            .purge_expired(ended.plus_seconds(REJECTED_RETENTION_S + 1))
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert!(s.task("r1").unwrap().is_none());
        assert!(s.task("c1").unwrap().is_some());
    }

    #[test]
    fn debug_leaves_out_content() {
        let mut r = record("t1", "m1", TaskState::Working);
        r.messages[0].parts[0].text = Some("PRIVATE-TEXT".into());
        assert!(!format!("{r:?}").contains("PRIVATE-TEXT"));
    }

    #[test]
    fn injected_crash_stops_later_writes_only() {
        let s = TaskStore::open_in_memory().unwrap();
        s.crash_after_state(TaskState::Working);
        s.insert_task(&record("t1", "m1", TaskState::Submitted), &[])
            .unwrap();
        s.update_task("t1", |t| {
            t.state = TaskState::Working;
            Some(Vec::new())
        })
        .unwrap();
        assert!(matches!(
            s.update_task("t1", |_| Some(Vec::new())),
            Err(StoreError::Injected)
        ));
        assert_eq!(s.task("t1").unwrap().unwrap().state, TaskState::Working);
    }

    #[test]
    fn revocation_pending_mark_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = TaskStore::open(&dir.path().join("t.db")).unwrap();
        assert!(s.pending_revocations().unwrap().is_empty());
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        s.lock()
            .execute(
                "INSERT INTO pending_revocations (grant_id, reason) VALUES (?1, 'why')",
                [g.as_str()],
            )
            .unwrap();
        assert_eq!(
            s.pending_revocations().unwrap(),
            [(g.clone(), "why".to_owned())]
        );
        // How far it got (audit CN-05): nothing yet.
        let none = RevocationProgress {
            stopped: false,
            audit_failures: 0,
        };
        assert_eq!(s.revocation_progress(&g).unwrap(), Some(none));
        s.mark_revocation_stopped(&g).unwrap();
        assert_eq!(s.note_revocation_audit_failure(&g).unwrap(), 1);
        assert_eq!(s.note_revocation_audit_failure(&g).unwrap(), 2);
        assert_eq!(
            s.revocation_progress(&g).unwrap(),
            Some(RevocationProgress {
                stopped: true,
                audit_failures: 2
            })
        );
        s.finish_revocation(&g, Timestamp::from_unix_seconds(1), &[])
            .unwrap();
        assert!(s.pending_revocations().unwrap().is_empty());
        assert_eq!(s.revocation_progress(&g).unwrap(), None);
        assert_eq!(s.note_revocation_audit_failure(&g).unwrap(), 0);
    }

    fn example_grant() -> Grant {
        let v: Value = serde_json::from_str(include_str!(
            "../../../docs/protocol/examples/grant.valid.json"
        ))
        .unwrap();
        Grant::from_value(&v).unwrap()
    }

    /// Beginning a revocation again keeps how far the pending one got: its
    /// stops are not run again and its failed audit attempts still count.
    #[test]
    fn beginning_a_revocation_again_keeps_its_progress() {
        let s = TaskStore::open_in_memory().unwrap();
        let g = example_grant();
        s.begin_revocation(&g, "first").unwrap();
        s.mark_revocation_stopped(&g.grant_id).unwrap();
        assert_eq!(s.note_revocation_audit_failure(&g.grant_id).unwrap(), 1);
        s.begin_revocation(&g, "second").unwrap();
        assert_eq!(
            s.revocation_progress(&g.grant_id).unwrap(),
            Some(RevocationProgress {
                stopped: true,
                audit_failures: 1
            })
        );
        assert_eq!(
            s.pending_revocations().unwrap(),
            [(g.grant_id.clone(), "second".to_owned())]
        );
    }

    /// A grant set aside as unreadable takes its pending revocation with
    /// it; one dropped by hand is gone too.
    #[test]
    fn a_set_aside_grant_has_no_pending_revocation() {
        let s = TaskStore::open_in_memory().unwrap();
        let g = example_grant();
        s.begin_revocation(&g, "").unwrap();
        s.lock()
            .execute(
                "UPDATE grants SET doc = '{' WHERE grant_id = ?1",
                [g.grant_id.as_str()],
            )
            .unwrap();
        assert!(
            s.set_aside_grant(&g.grant_id, Timestamp::from_unix_seconds(1))
                .unwrap()
        );
        assert!(s.pending_revocations().unwrap().is_empty());
        s.begin_revocation(&g, "").unwrap();
        s.drop_pending_revocation(&g.grant_id).unwrap();
        assert!(s.pending_revocations().unwrap().is_empty());
    }

    #[test]
    fn runtime_context_is_stable_per_grant_and_context() {
        let s = TaskStore::open_in_memory().unwrap();
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        let first = s.runtime_context(&g, "c1", || "r1".into()).unwrap();
        let again = s.runtime_context(&g, "c1", || "r2".into()).unwrap();
        let other = s.runtime_context(&g, "c2", || "r3".into()).unwrap();
        assert_eq!(
            (first.as_str(), again.as_str(), other.as_str()),
            ("r1", "r1", "r3")
        );
    }

    /// A runtime context records whether a message B did not approve went
    /// into it; contexts from before the record count as having had one,
    /// and a fresh one after a lost turn has none.
    #[test]
    fn a_runtime_context_records_unapproved_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        {
            let c = Connection::open(&path).unwrap();
            for m in &MIGRATIONS[..3] {
                c.execute_batch(m).unwrap();
            }
            c.pragma_update(None, "user_version", 3).unwrap();
            c.execute(
                "INSERT INTO contexts (grant_id, context_id, runtime_context_id) VALUES (?1, 'c0', 'r0')",
                params![g.as_str()],
            )
            .unwrap();
            // A task still in it, so migration 9 keeps the mapping.
            let v = serde_json::to_value(record("t0", "m0", TaskState::Working)).unwrap();
            c.execute(
                "INSERT INTO tasks (task_id, requester, message_id, grant_id, context_id, state,
                                    created_at, updated_at, terminal_at, record)
                 VALUES ('t0', ?1, 'm0', ?2, 'c0', 'TASK_STATE_WORKING', 0, 0, NULL, ?3)",
                params![requester().as_str(), g.as_str(), v.to_string()],
            )
            .unwrap();
        }
        let s = TaskStore::open(&path).unwrap();
        assert_eq!(
            s.context_mapping(&g, "c0").unwrap(),
            Some(("r0".into(), true))
        );
        assert_eq!(s.context_mapping(&g, "c1").unwrap(), None);
        s.map_runtime_context(&g, "c1", "r1", false).unwrap();
        assert_eq!(
            s.context_mapping(&g, "c1").unwrap(),
            Some(("r1".into(), false))
        );
        s.map_runtime_context(&g, "c1", "r1", true).unwrap();
        assert_eq!(
            s.context_mapping(&g, "c1").unwrap(),
            Some(("r1".into(), true))
        );
        s.rotate_runtime_context(&g, "c1", "r1", || "r2".into())
            .unwrap();
        assert_eq!(
            s.context_mapping(&g, "c1").unwrap(),
            Some(("r2".into(), false))
        );
    }

    #[test]
    fn a_runtime_context_rotates_once_per_lost_one() {
        let s = TaskStore::open_in_memory().unwrap();
        let g: Uuid7 = "019a7a3e-4000-7000-8000-000000000001".parse().unwrap();
        s.runtime_context(&g, "c1", || "r1".into()).unwrap();
        let rotated = s
            .rotate_runtime_context(&g, "c1", "r1", || "r2".into())
            .unwrap();
        assert_eq!(rotated, "r2");
        assert_eq!(s.runtime_context(&g, "c1", || "x".into()).unwrap(), "r2");
        // A second loss reported for the old context changes nothing.
        let again = s
            .rotate_runtime_context(&g, "c1", "r1", || "r3".into())
            .unwrap();
        assert_eq!(again, "r2");
        // A context never mapped gets the fresh one.
        let fresh = s
            .rotate_runtime_context(&g, "c9", "r0", || "r9".into())
            .unwrap();
        assert_eq!(fresh, "r9");
        assert_eq!(s.runtime_context(&g, "c2", || "r4".into()).unwrap(), "r4");
    }
}
