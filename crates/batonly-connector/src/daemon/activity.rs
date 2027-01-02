//! B's view of what A's tasks are doing (#388): running, waiting for B,
//! and recently ended, with who sent each, what A asked, the mode, who
//! pays, and the spend so far.
//!
//! Read-only, like [`super::inspect`]: it opens the task store read-only
//! (never migrating a running connector's store) and works whether the
//! connector runs or not. Nothing here reaches A. The CLI
//! (`batonly connector activity`) and the desktop app's control API (#387)
//! format it; nothing here is formatted for a terminal.
//!
//! A task whose text looks like a direct request for the agent's skill
//! instructions carries `extraction_flag` (#424).
//!
//! Everything from A is untrusted: A's message is shown as B's approval
//! view shows it ([`super::approval_text`]: hidden characters escaped as
//! `⟨U+XXXX⟩`, counted), and the agent and skill IDs A named (a rejected
//! task's may be anything) are escaped the same way.

use std::collections::HashSet;
use std::path::Path;

use batonly_core::a2a::TaskState;
use batonly_core::text::reveal_hidden;
use batonly_core::types::{DeviceId, Mode, Timestamp, Usd};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{DaemonError, connector_dir, is_file_part, is_running, setup, wire::WireStore};
use crate::notices;
use crate::store::{TaskRecord, TaskStore};

/// The wire store meta key holding since when B has paused sharing
/// (#389), as a timestamp. Absent: sharing is on.
pub const SHARING_PAUSED_KEY: &str = "sharing/paused_since";

/// Which ended tasks [`activity`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityQuery {
    /// At most this many ended tasks, the most recently ended first.
    pub recent_limit: u32,
    /// Only tasks that ended within this many hours.
    pub recent_hours: u32,
}

impl Default for ActivityQuery {
    fn default() -> Self {
        Self {
            recent_limit: 20,
            recent_hours: 24,
        }
    }
}

/// Who pays for the model tokens of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Payer {
    /// B (this device): Mode 1, on B's own model account.
    Provider,
    /// A, with a capped key through B's proxy: Modes 2 and 3.
    Requester,
}

impl Payer {
    /// Who pays in `mode`.
    #[must_use]
    pub fn of(mode: Mode) -> Self {
        match mode {
            Mode::BHosts => Self::Provider,
            Mode::APaysTokens | Mode::AHostsExecution => Self::Requester,
        }
    }
}

/// One of A's tasks, for B.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent facts in the owner activity response.
pub struct ActivityTask {
    /// The task (B's ID; `batonly connector stop` takes it).
    pub task_id: String,
    /// The device that sent it.
    pub requester: DeviceId,
    /// That device for people: its paired name, cleaned, and the start of
    /// its ID ([`notices::peer_label`]).
    pub requester_label: String,
    /// The agent A named, hidden characters escaped.
    pub agent_id: String,
    /// The skill A named, hidden characters escaped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// The mode number (1, 2 or 3).
    pub mode: u64,
    /// Who pays for the tokens.
    pub payer: Payer,
    /// The A2A state (`TASK_STATE_WORKING`, ...).
    pub state: String,
    /// The task reason, when it has one ([errors.md § Task reasons]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The pre-admission box check prevented the task from starting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub box_probe_failed: bool,
    /// Who the task waits for (`provider` or `requester`), when it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Attempt in its resubmission chain, from 1.
    pub attempt: u32,
    /// When it arrived.
    pub created_at: Timestamp,
    /// When it first started working (its wall clock runs from here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// A waiting approval ends with `approval_timeout` at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_deadline: Option<Timestamp>,
    /// Model spend so far, as B's Mode 2 proxy counted it. `None` when not
    /// known: Mode 1 runs on B's own model account, which the connector
    /// does not see.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_usd: Option<Usd>,
    /// Model requests through the proxy so far (Mode 2).
    pub turns: u64,
    /// The task's spend cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_cap_usd: Option<Usd>,
    /// The task's model-request cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns_cap: Option<u64>,
    /// The task's wall-clock cap, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_cap_s: Option<u64>,
    /// C89 (#1777): on a task to an agent offered as cards, the card ID (Version 1's
    /// task ID), the same on every version of one card; the owner's window shows a
    /// card once, at its newest version ([`TaskRecord::card_id`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    /// C89: which version of its card this task is, from 1 (a task stored before C21
    /// counts as 1 once it has a `card_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// For an ended task: whether the runtime may still be running its
    /// turn (a stop that did not take), when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_may_continue: Option<bool>,
    /// A's first message as the runtime gets it, escaped as in B's
    /// approval view ([`super::approval_text`]).
    pub text: String,
    /// How many invisible characters `text` shows escaped.
    pub hidden: usize,
    /// How many joiners, selectors and soft hyphens `text` keeps as they
    /// are.
    pub unusual: usize,
    /// More of those than ordinary text needs: views warn.
    pub many_unusual: bool,
    /// Files A attached (named in `text`, contents not shown).
    pub files: usize,
    /// Follow-up messages from A after the first (answers to the agent's
    /// questions); not in `text`.
    pub follow_ups: usize,
    /// #424: the extraction pattern A's text matched
    /// ([`crate::disclosure::extraction_rule`]: `ignore_instructions`,
    /// `reveal_instructions` or `ask_instructions`), first message first,
    /// then the answers; the audit log has an `extraction_flag` record for
    /// it. A flag for B: the task was not refused for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction_flag: Option<String>,
    /// A starter task (starter-tasks.md § 3.2): B pays, as one of the
    /// requester's free tasks. Absent on every other task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<crate::approval_view::StarterPays>,
    /// The HTTP status of the last model call that got no result from the
    /// provider, when the task ended `FAILED` and had such a call (#783); a
    /// later call may have succeeded. Absent when upstream was not reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
    /// What kind that call was (a fixed word, `rate_limited`,
    /// `payment_required`, ...): never the provider's reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_class: Option<String>,
    /// #846: the reply check withheld this task's reply (it ended `FAILED`
    /// `reply_withheld`). Absent (false) on every other task, and on every
    /// task until the check is wired in. Separate from `extraction_flag`,
    /// which only says A asked directly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_withheld: bool,
    /// #846, audit-only mode: the check would have withheld a reply and
    /// delivered it. Absent (false) otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_would_withhold: bool,
    /// Why, with either of the two above: one of
    /// [`crate::audit::REPLY_CLASSES`], or `other` for a class this build
    /// does not know. A code, never text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_withheld_class: Option<String>,
}

impl ActivityTask {
    /// The view of `t`; `data_dir` names the requester from its peer file.
    #[must_use]
    pub fn from_record(t: &TaskRecord, data_dir: Option<&Path>) -> Self {
        let first = t.messages.first();
        let shown = first.map(super::approval_text).unwrap_or_default();
        let meta_str = |k: &str| t.meta.get(k).and_then(Value::as_str).map(str::to_owned);
        Self {
            task_id: t.task_id.clone(),
            requester: t.requester.clone(),
            requester_label: notices::peer_label(data_dir, &t.requester),
            agent_id: reveal_hidden(&t.agent_id).text,
            skill_id: t.skill_id.as_deref().map(|s| reveal_hidden(s).text),
            mode: t.mode.number(),
            payer: Payer::of(t.mode),
            state: t.state.as_str().to_owned(),
            reason: meta_str("reason"),
            box_probe_failed: t.state == TaskState::Failed && t.runtime.box_probe_failed,
            waiting_on: (!t.state.is_terminal())
                .then(|| meta_str("waiting_on"))
                .flatten(),
            attempt: t.attempt,
            created_at: t.created_at,
            started_at: t.started_at,
            updated_at: t.updated_at,
            ended_at: t.terminal_at,
            approval_deadline: (t.state == TaskState::AuthRequired)
                .then_some(t.approval_deadline)
                .flatten(),
            spend_usd: t.consumption.spend_usd.clone(),
            turns: t.consumption.turns,
            spend_cap_usd: t.caps.spend_usd.clone(),
            turns_cap: t.caps.turns,
            wall_clock_cap_s: t.caps.wall_clock_s,
            card_id: t.card_id.clone(),
            version: t.card_id.as_ref().map(|_| t.version.unwrap_or(1)),
            runtime_may_continue: t
                .state
                .is_terminal()
                .then(|| t.meta.get("runtime_may_continue").and_then(Value::as_bool))
                .flatten(),
            files: first.map_or(0, |m| m.parts.iter().filter(|p| is_file_part(p)).count()),
            follow_ups: t.messages.len().saturating_sub(1),
            extraction_flag: t
                .messages
                .iter()
                .find_map(crate::disclosure::message_extraction_rule)
                .map(str::to_owned),
            starter: t
                .starter
                .as_ref()
                .map(|s| crate::approval_view::StarterPays {
                    used: s.used,
                    of: s.of,
                    cap_usd: s.cap_usd.clone(),
                }),
            upstream_status: t.upstream_failure.and_then(|f| f.status),
            upstream_class: t.upstream_failure.map(|f| f.class.as_str().to_owned()),
            reply_withheld: t.reply_withheld,
            reply_would_withhold: t.reply_would_withhold,
            reply_withheld_class: (t.reply_withheld || t.reply_would_withhold)
                .then(|| {
                    t.reply_withheld_class
                        .as_deref()
                        .map(crate::audit::reply_class)
                })
                .flatten()
                .map(str::to_owned),
            hidden: shown.hidden,
            unusual: shown.unusual,
            many_unusual: shown.is_unusual(),
            text: shown.text,
        }
    }
}

/// What A's tasks are doing ([`activity`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Activity {
    /// Whether a connector runs on the data directory now. When not, no
    /// task makes progress, and "running" tasks are interrupted when it
    /// starts (or picked up again where the runtime kept them).
    pub connector_running: bool,
    /// Since when B has paused sharing ([`sharing_paused`]), if B has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing_paused_since: Option<Timestamp>,
    /// The supervisor's report (#289), when there is anything to report:
    /// connector tasks restarted after a panic, inbox rows set aside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<super::supervise::Health>,
    /// Queued, working, or waiting for A's answer: oldest first.
    pub running: Vec<ActivityTask>,
    /// Waiting for B's approval (`AUTH_REQUIRED`): oldest first.
    pub waiting: Vec<ActivityTask>,
    /// Ended within the query's window, the most recently ended first.
    pub recent: Vec<ActivityTask>,
}

/// Running, waiting and recently ended tasks, as of `now`. Read-only;
/// works with the connector stopped.
///
/// # Errors
///
/// The task store cannot be read, or was written by another connector
/// version.
pub fn activity(
    data_dir: &Path,
    query: ActivityQuery,
    now: Timestamp,
) -> Result<Activity, DaemonError> {
    activity_capped(data_dir, query, now, usize::MAX).map(|(a, _, _)| a)
}

/// [`activity`], building a view (which reads the requester's peer file)
/// for at most `open_cap` waiting and `open_cap` running tasks: of the
/// rest only the IDs are kept, and their numbers are returned as
/// `(activity, waiting_left, running_left)`. The control socket's `activity.list` uses it, so a
/// request costs the cap, not every open task.
///
/// # Errors
///
/// The wire store or the task store cannot be read.
pub(crate) fn activity_capped(
    data_dir: &Path,
    query: ActivityQuery,
    now: Timestamp,
    open_cap: usize,
) -> Result<(Activity, usize, usize), DaemonError> {
    activity_capped_between(data_dir, query, now, open_cap, || {})
}

/// [`activity_capped`] with `between` run after the first read of the open
/// tasks and before the reads that follow: where a task can end (tests end
/// one there).
fn activity_capped_between(
    data_dir: &Path,
    query: ActivityQuery,
    now: Timestamp,
    open_cap: usize,
    between: impl FnOnce(),
) -> Result<(Activity, usize, usize), DaemonError> {
    // The open tasks past the cap, by ID: counted only after the second
    // look below (one that ended meanwhile is not "left").
    let mut left = (Vec::<String>::new(), Vec::<String>::new());
    let mut out = Activity {
        connector_running: is_running(data_dir),
        sharing_paused_since: sharing_paused(data_dir)?,
        health: super::supervise::health(data_dir)
            .ok()
            .filter(|h| !h.is_clean()),
        ..Activity::default()
    };
    let path = connector_dir(data_dir).join("tasks.sqlite");
    if !path.exists() {
        return Ok((out, 0, 0));
    }
    let store = TaskStore::open_read_only(&path).map_err(setup)?;
    let view = |t: &TaskRecord| ActivityTask::from_record(t, Some(data_dir));
    for t in store.open_tasks().map_err(setup)? {
        let (list, over) = if t.state == TaskState::AuthRequired {
            (&mut out.waiting, &mut left.0)
        } else {
            (&mut out.running, &mut left.1)
        };
        if list.len() < open_cap {
            list.push(view(&t));
        } else {
            over.push(t.task_id.clone());
        }
    }
    between();
    let since = now.plus_seconds(-i64::from(query.recent_hours) * 3600);
    out.recent = store
        .ended_tasks(since, query.recent_limit)
        .map_err(setup)?
        .iter()
        .map(view)
        .collect();
    // The open tasks and the ended ones are two reads: look at the open
    // ones once more, after the ended. Whatever ended meanwhile leaves the
    // open lists and the numbers past the cap, whether or not the display
    // limit (which may be 0) or window put it in `recent`.
    let any_open = !out.running.is_empty()
        || !out.waiting.is_empty()
        || !left.0.is_empty()
        || !left.1.is_empty();
    if any_open {
        let still: HashSet<String> = store
            .open_tasks()
            .map_err(setup)?
            .into_iter()
            .map(|t| t.task_id)
            .collect();
        keep_open(&mut out, &mut left.0, &mut left.1, &still);
    }
    Ok((out, left.0.len(), left.1.len()))
}

/// Leave in the open lists, and among those past the cap
/// (`waiting_over`, `running_over`), only the tasks `still` open.
fn keep_open(
    a: &mut Activity,
    waiting_over: &mut Vec<String>,
    running_over: &mut Vec<String>,
    still: &HashSet<String>,
) {
    a.running.retain(|t| still.contains(&t.task_id));
    a.waiting.retain(|t| still.contains(&t.task_id));
    waiting_over.retain(|id| still.contains(id));
    running_over.retain(|id| still.contains(id));
}

/// Since when B has paused sharing (#389), from the connector's wire store;
/// `None` when sharing is on or the connector never ran here. Opened
/// read-only, never created or migrated: a store with no `meta` table (or
/// no row) is not paused.
///
/// # Errors
///
/// The wire store cannot be read.
pub fn sharing_paused(data_dir: &Path) -> Result<Option<Timestamp>, DaemonError> {
    use rusqlite::OptionalExtension as _;
    let path = connector_dir(data_dir).join("wire.sqlite");
    if !path.exists() {
        return Ok(None);
    }
    // Tried again for a moment when the first read can't open the `-wal`
    // or `-shm` file beside a running connector (#1337).
    let read = |conn: &rusqlite::Connection| -> Result<Option<String>, rusqlite::Error> {
        let has_meta: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
            [],
            |r| r.get(0),
        )?;
        if !has_meta {
            return Ok(None);
        }
        conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [SHARING_PAUSED_KEY],
            |r| r.get(0),
        )
        .optional()
    };
    let value = crate::sqlite_open::read_only(&path, &crate::sqlite_open::DEFAULT, read)
        .map_err(|e| DaemonError::from(super::WireError::from(e)))?;
    Ok(value.map(|v| parse_paused(&v)))
}

/// A stored pause time. A value that does not parse still means paused
/// (since the Unix epoch): B asked to stop, and only Resume undoes that.
fn parse_paused(v: &str) -> Timestamp {
    v.parse::<Timestamp>()
        .unwrap_or_else(|_| Timestamp::from_unix_seconds(0))
}

/// [`SHARING_PAUSED_KEY`] from `wire` ([`parse_paused`]).
pub(super) fn read_paused(wire: &WireStore) -> Result<Option<Timestamp>, super::WireError> {
    Ok(wire.meta(SHARING_PAUSED_KEY)?.map(|v| parse_paused(&v)))
}

#[cfg(test)]
mod two_read_tests {
    use super::*;
    use batonly_core::a2a::TaskState;
    use serde_json::json;

    /// C89 (#1777): the items of `activity.list` carry the card ID and the
    /// version of a task to an agent offered as cards, the same card ID on
    /// every version, and neither on any other task.
    #[test]
    fn a_card_task_carries_its_card_id_and_version_and_a_plain_task_omits_both() {
        let item = |card: Option<&str>, version: Option<u32>| {
            let mut r = crate::store::tests::record("t", "m", TaskState::Working);
            r.card_id = card.map(str::to_owned);
            r.version = version;
            serde_json::to_value(ActivityTask::from_record(&r, None)).unwrap()
        };
        let v1 = item(Some("t1"), Some(1));
        let v2 = item(Some("t1"), Some(2));
        assert_eq!((&v1["card_id"], &v1["version"]), (&json!("t1"), &json!(1)));
        assert_eq!((&v2["card_id"], &v2["version"]), (&json!("t1"), &json!(2)));
        // A card task stored before C21 has no version and counts as 1.
        assert_eq!(item(Some("t1"), None)["version"], json!(1));
        // Not a card: neither member is there.
        let plain = item(None, None);
        assert!(
            plain.get("card_id").is_none() && plain.get("version").is_none(),
            "{plain}"
        );
    }

    /// A task that ended between the reads leaves the open lists and the
    /// numbers past the cap, also when the display limit is 0 and `recent`
    /// never shows it.
    #[test]
    fn a_task_that_ended_between_the_reads_is_not_listed_or_counted_as_open() {
        let t = |id: &str, state| {
            ActivityTask::from_record(&crate::store::tests::record(id, id, state), None)
        };
        // `recent_limit: 0`: nothing ended is listed.
        let mut a = Activity {
            running: vec![t("ran", TaskState::Working), t("still", TaskState::Working)],
            waiting: vec![t("waited", TaskState::AuthRequired)],
            ..Activity::default()
        };
        // Past the cap: a running one that ended, a waiting one still open.
        let mut waiting_over = vec!["later".to_owned()];
        let mut running_over = vec!["past".to_owned()];
        let still = ["still", "later"].map(str::to_owned).into_iter().collect();
        keep_open(&mut a, &mut waiting_over, &mut running_over, &still);
        let ids = |l: &[ActivityTask]| l.iter().map(|t| t.task_id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&a.running), ["still"]);
        assert!(a.waiting.is_empty());
        assert_eq!(waiting_over, ["later"]);
        assert!(running_over.is_empty(), "an ended task counted as running");
        assert!(a.recent.is_empty());
    }

    /// Through the read itself, with `recent_limit: 0`: tasks that end
    /// between the two reads are neither listed nor counted as open, whether
    /// the cap lists them, only counts them, or both.
    #[test]
    fn activity_leaves_out_what_ends_between_its_reads() {
        for cap in 0..=3 {
            let dir = tempfile::tempdir().unwrap();
            let cdir = connector_dir(dir.path());
            std::fs::create_dir_all(&cdir).unwrap();
            let store = TaskStore::open(&cdir.join("tasks.sqlite")).unwrap();
            for id in ["a", "b", "c"] {
                let t = crate::store::tests::record(id, id, TaskState::Working);
                store.insert_task(&t, &[]).unwrap();
            }
            let query = ActivityQuery {
                recent_limit: 0,
                recent_hours: 24,
            };
            let (a, waiting_left, running_left) =
                activity_capped_between(dir.path(), query, Timestamp::now(), cap, || {
                    for id in ["a", "c"] {
                        store
                            .update_task(id, |t| {
                                t.state = TaskState::Completed;
                                Some(Vec::new())
                            })
                            .unwrap();
                    }
                })
                .unwrap();
            assert!(a.recent.is_empty(), "cap {cap}");
            assert!(
                a.running.iter().all(|t| t.task_id == "b"),
                "cap {cap}: an ended task listed"
            );
            assert_eq!(a.running.len() + running_left, 1, "cap {cap}");
            assert!(a.waiting.is_empty() && waiting_left == 0, "cap {cap}");
        }
    }
}
