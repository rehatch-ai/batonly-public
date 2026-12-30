//! Grant policy engine: admission of new tasks, B's approvals and follow-up
//! messages ([task-lifecycle.md §
//! Admission](../../../docs/protocol/task-lifecycle.md#admission),
//! [grant.md](../../../docs/protocol/grant.md)).
//!
//! Pure logic: the caller looks up the current grant, counts open tasks,
//! reads the clock and the owner's switches ([`AgentOffer::owner`]); this
//! module only decides.
//!
//! # Caller contract
//!
//! 1. After [`admit`], branch on [`Admission::invalid_params`] **first**. If
//!    it is set, answer with that JSON-RPC error (`-32602`), create no task
//!    and write **no** admission record to the audit log: the request's
//!    values may have no canonical form (a `grant_revision` above 2^53 − 1),
//!    and [`crate::audit::AuditLog::append`] refuses them with an error.
//!    Only then look at [`Admission::decision`].
//! 2. Store [`Decision::NeedsApproval`]'s `approval_deadline` with the task
//!    and pass it to [`resolve_pending_approval`]; it is the only deadline.

use std::collections::BTreeSet;

use batonly_core::grant::{
    AgentGrant, AgentStarter, Caps, Grant, GrantStatus, Mode2Format, Mode2Provider, SkillPolicy,
};
use batonly_core::jcs::MAX_SAFE_INTEGER;
use batonly_core::mode3::{CardSandbox, EgressEntry, Mode3Request};
use batonly_core::protocol::{JSONRPC_INVALID_PARAMS, TaskReason};
use batonly_core::types::{DeviceId, Mode, Timestamp, Usd, Uuid7};

use crate::starter::StarterContext;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Inline text limit per message ([envelope.md § Size
/// limits](../../../docs/protocol/envelope.md#size-limits)), 32 KiB.
pub const MAX_INLINE_TEXT_BYTES: usize = 32 * 1024;

/// A Mode 2 credential must have at least this many seconds left at
/// admission (task-lifecycle.md § Admission, step 6).
pub const CREDENTIAL_MIN_REMAINING_S: i64 = 600;

/// A2A JSON-RPC `TaskNotFoundError`, for follow-ups to tasks the sender
/// cannot see.
pub const JSONRPC_TASK_NOT_FOUND: i64 = -32001;

/// The parts of a Mode 2 credential admission looks at. The key itself never
/// reaches the policy engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialInfo {
    /// Key provider.
    pub provider: Mode2Provider,
    /// API format of the key's endpoint.
    pub format: Mode2Format,
    /// When the key expires.
    pub expires_at: Timestamp,
}

/// A new task as A sent it: the envelope's authenticated sender and the
/// fields of the Batonly task sidecar admission needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRequest {
    /// The envelope's verified sender device.
    pub sender: DeviceId,
    /// `task.grant_id`.
    pub grant_id: Uuid7,
    /// `task.grant_revision`: the revision A believes is current.
    pub grant_revision: u64,
    /// `task.agent_id`.
    pub agent_id: String,
    /// `task.skill_id`, if A named one.
    pub skill_id: Option<String>,
    /// `task.mode`.
    pub mode: Mode,
    /// `task.caps`, if A set any.
    pub caps: Option<Caps>,
    /// `task.credential` (Mode 2).
    pub credential: Option<CredentialInfo>,
    /// Total bytes of inline text parts in the message.
    pub inline_text_bytes: usize,
    /// Whether the message has `raw` parts (never accepted).
    pub has_raw_parts: bool,
    /// Whether the message holds Unicode tag characters
    /// ([`batonly_core::a2a::Message::has_tag_chars`], never accepted).
    pub has_tag_chars: bool,
    /// A's untyped `mode3` sidecar block (`task.mode3`), when present.
    pub mode3: Option<Value>,
}

/// What B's setup offers for one agent: the skills the runtime's agent has
/// and the modes B's connector supports for it (the Agent Card side of
/// admission steps 3 and 4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentOffer {
    /// Skill IDs the agent knows.
    pub skills: BTreeSet<String>,
    /// Each skill's card name (its `AgentSkill` name) and one line, by ID:
    /// the drafted sentence of a card is made from them (N20, C20,
    /// [`crate::cards::cards_of`]), the same way for the Agent Card and for
    /// admission.
    pub skill_labels: std::collections::BTreeMap<String, crate::cards::Label>,
    /// The connector folder whose owner's switches apply to this agent
    /// (C19, [`crate::owner_skills`]); `None` for a setup without them (the
    /// fake runtime, tests). The orchestrator reads them into
    /// [`Self::owner`] for each card.
    pub owner_dir: Option<std::path::PathBuf>,
    /// The owner's switches as read for this card (`Err`: they could not be
    /// read, and every Mode 1 and 2 task is refused `skill_denied`). `None`:
    /// none apply, and the grant alone decides.
    pub owner: Option<Result<crate::owner_skills::OwnerView, String>>,
    /// Modes the connector can run this agent in.
    pub modes: BTreeSet<Mode>,
    /// The skills whose text the runtime gives this agent's model in every
    /// Mode 1 and 2 task, whichever skill a task names (#427: the shared
    /// skills B approved and listed for it). Their grant policies apply to
    /// every such task: admission takes the strictest.
    pub loaded: BTreeSet<String>,
    /// The skills the requester's copy carries, when this offer is for an
    /// agent served with a copy per requester (#44); `None` for a shared
    /// agent or a setup without copies. A named skill outside this set is
    /// `skill_unknown` even when the grant's default would be `ask` or
    /// `auto`: the copy has no text for it, so it cannot run there.
    pub carried_skills: Option<BTreeSet<String>>,
    /// The copy record could not be read (`carried_skills` is then empty
    /// as well): every named Mode 1/2 skill is `skill_unknown`, never a
    /// fallback to the connector-wide loaded set.
    pub carried_unreadable: bool,
    /// The caps beyond the wall clock the connector enforces in Mode 1
    /// (#284). None by default (O21: no proxy in the model path).
    pub mode1_caps: Mode1Caps,
    /// The card-side sandbox for the agent (Mode 3); `None` when Mode 3 is
    /// not listed.
    pub mode3: Option<CardSandbox>,
    /// The skills a Mode 3 task may name: those of the agent's approved
    /// Mode 3 template (`runs_in` `mode3`, agent-card.md § Skills). A Mode
    /// 3 task is checked against these, never against [`Self::skills`].
    pub mode3_skills: BTreeSet<String>,
}

impl AgentOffer {
    /// The cards' own settings when the agent is offered as cards (C18:
    /// the owner's record, read for this card, exists). `None`: it is not,
    /// or the record could not be read (admission then refuses every Mode
    /// 1 and 2 card, [`admit`]).
    #[must_use]
    pub fn cards(&self) -> Option<&std::collections::BTreeMap<String, crate::cards::CardSetting>> {
        match &self.owner {
            Some(Ok(v)) => v.cards.as_ref(),
            _ => None,
        }
    }

    /// The cards the agent has now ([`crate::cards::cards_of`]).
    #[must_use]
    pub fn card_list(&self) -> std::collections::BTreeMap<String, crate::cards::Card> {
        self.cards().map_or_else(Default::default, |settings| {
            crate::cards::cards_of(
                settings,
                self.skill_labels.iter().map(|(id, l)| (id.as_str(), l)),
            )
        })
    }
}

/// A friend's card's spend limit on the owner's key (C16): the grant's own
/// when it is lower, else [`crate::daemon::ADMISSION_SPEND_USD`].
fn friends_card_limit(own: Option<Usd>) -> Usd {
    let most: Usd = crate::daemon::ADMISSION_SPEND_USD
        .parse()
        .unwrap_or_else(|_| unreachable!("ADMISSION_SPEND_USD is a valid amount"));
    match own {
        Some(o) if o < most => o,
        _ => most,
    }
}

/// Which of the grant's per-task caps, beyond the wall clock, B's connector
/// enforces in Mode 1, on B's own key (#284). Those it does not enforce are
/// left out of a Mode 1 task's effective caps, which tells A so (O21).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mode1Caps {
    /// `spend_usd`: the Mode 1 proxy prices B's model (OpenRouter lists
    /// it).
    pub spend: bool,
    /// `turns`: the Mode 1 proxy counts B's model requests.
    pub turns: bool,
    /// Friends' cards on the owner's key (C16): every Mode 1 card is held
    /// to at most [`crate::daemon::ADMISSION_SPEND_USD`]. A
    /// grant with no spend limit gets that one, a grant with a lower one
    /// keeps its own (Sam, 15 Dec: US$0.50 per card).
    pub friends: bool,
}

/// Mode 3 admission context: facts specific to Mode 3 that the caller
/// supplies.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mode3Context<'a> {
    /// Whether Mode 3 is served by the daemon. `false` by default: a Mode
    /// 3 request that passes every other check is refused with
    /// `mode_not_allowed` ("mode 3 is not available yet") at the end of
    /// admission.
    pub served: bool,
    /// B's template check failed now: `Some` with the problem's Display
    /// string -> `mode_not_allowed`.
    pub template_problem: Option<&'a str>,
    /// The relay advertises `stream`. `false` -> `mode_not_allowed`.
    pub relay_stream: bool,
    /// Open Mode 3 tasks on this connector, not counting this one.
    pub open: u64,
    /// Open Mode 3 tasks of this sender on this connector, not counting
    /// this one.
    pub open_for_peer: u64,
    /// `[mode3] max_concurrent`.
    pub max_concurrent: u64,
    /// `[mode3] max_per_peer`.
    pub max_per_peer: u64,
}

/// Facts about the moment of admission that the caller supplies.
#[derive(Debug, Clone, Copy)]
pub struct AdmissionContext<'a> {
    /// The connector's clock.
    pub now: Timestamp,
    /// Non-terminal tasks under this grant, not counting this one.
    pub open_tasks: u64,
    /// What B's setup offers for the requested agent; an agent B's setup does
    /// not know gets an empty offer.
    pub offer: &'a AgentOffer,
    /// Whether B holds the pair with the request's sender as own-device
    /// ([pairing.md § Own devices](../../../docs/protocol/pairing.md#own-devices)):
    /// B's user marked it, and B treats it as verified with the version 2
    /// code. Only a Mode 3 request looks at it (step 4, second part). The
    /// caller answers `false` whenever it cannot tell.
    pub own_device: bool,
    /// Mode 3 context.
    pub mode3: Mode3Context<'a>,
    /// Starter tasks (starter-tasks.md § 4.2), filled by the orchestrator
    /// from the ledger. The default is "unavailable, nothing left".
    pub starter: StarterContext,
}

/// The decision for one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Start the task (`SUBMITTED`, then `WORKING`).
    Admit {
        /// Effective caps, returned to A in the task metadata.
        effective_caps: Caps,
    },
    /// The skill is `ask`: wait in `AUTH_REQUIRED` for B
    /// (`awaiting_provider_approval`).
    NeedsApproval {
        /// Effective caps if B approves.
        effective_caps: Caps,
        /// When the wait ends with `approval_timeout`. The caller stores it
        /// with the task and passes it to [`resolve_pending_approval`]; it
        /// is the only deadline, whatever later revisions say.
        approval_deadline: Timestamp,
    },
    /// End the task `REJECTED` with this reason.
    Reject {
        /// The task reason.
        reason: TaskReason,
        /// Human text for the status message.
        detail: String,
    },
}

/// The outcome of admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    /// What to do with the task.
    pub decision: Decision,
    /// The grant revision the decision was made against (the connector's
    /// current one), if a grant was found.
    pub evaluated_revision: Option<u64>,
    /// A named a revision other than the current one: send A the current
    /// grant with `grant.issue`, whatever the decision.
    pub send_current_grant: bool,
    /// The request has bad params ([`check_request`] failed): answer with
    /// this JSON-RPC error (`-32602`), create no task and write no admission
    /// record. `decision` is then a rejection, for a caller that ignores
    /// this field.
    pub invalid_params: Option<FollowUpRejection>,
    /// Set when the task is admitted (or waits for B) as a NEW starter
    /// task: the unit the caller reserves in the insert transaction.
    pub starter: Option<StarterGrant>,
}

/// What admission tells the caller about a new starter task, so it builds
/// the unit (starter-tasks.md § 3.2): the allowance of the admitting
/// revision and the task's spend cap, which is also its share of the day's
/// budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarterGrant {
    /// `starter.tasks` of the revision that admitted it.
    pub of: u64,
    /// `starter.spend_usd`: never A's lower cap.
    pub cap_usd: Usd,
}

/// B's answer to an approval request, or its absence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// B approved.
    Approved,
    /// B declined.
    Denied,
    /// `timeouts.approval_s` passed without an answer.
    TimedOut,
}

/// The most characters B's note on a decline holds, after trimming (#407).
pub const DECLINE_NOTE_MAX_CHARS: usize = 500;

/// B's note on a decline (#407): plain text B wrote for A, checked. It
/// goes to A as the declined task's status message and `detail`, and into
/// B's own record of the decision (the grant's log); nowhere else.
///
/// Only [`Self::parse`] makes one: at most [`DECLINE_NOTE_MAX_CHARS`]
/// characters after trimming, and no character a person can't see or that
/// moves text around ([`batonly_core::text::is_hidden`]: control
/// characters, bidirectional controls, zero-width characters and the like)
/// other than a line feed; a tab is refused too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclineNote(String);

/// Why a note on a decline was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclineNoteError {
    /// Over [`DECLINE_NOTE_MAX_CHARS`] characters after trimming.
    TooLong {
        /// Its length in characters, after trimming.
        chars: usize,
    },
    /// It holds a character other than a line feed that a person can't
    /// see, or a tab.
    HiddenCharacter,
}

impl std::fmt::Display for DeclineNoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong { chars } => write!(
                f,
                "the note is {chars} characters long; at most {DECLINE_NOTE_MAX_CHARS} are sent"
            ),
            Self::HiddenCharacter => f.write_str(
                "the note holds a control or invisible character; only plain text and line breaks are sent",
            ),
        }
    }
}

impl DeclineNote {
    /// Check `raw`, trimmed. An empty note (or only white space) is no
    /// note: `Ok(None)`.
    ///
    /// # Errors
    ///
    /// [`DeclineNoteError`]: too long, or a hidden character.
    pub fn parse(raw: &str) -> Result<Option<Self>, DeclineNoteError> {
        let text = raw.trim();
        if text.is_empty() {
            return Ok(None);
        }
        if text
            .chars()
            .any(|c| c == '\t' || batonly_core::text::is_hidden(c))
        {
            return Err(DeclineNoteError::HiddenCharacter);
        }
        let chars = text.chars().count();
        if chars > DECLINE_NOTE_MAX_CHARS {
            return Err(DeclineNoteError::TooLong { chars });
        }
        Ok(Some(Self(text.to_owned())))
    }

    /// The note's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the current grant has B approve A's answers on an open task of
/// `skill_id` with agent `agent_id` in `mode`. Used for A's answers to
/// `INPUT_REQUIRED`, which [`check_follow_up`] has admitted. The policy is
/// the one admission applies now: the named skill's (or the default; with
/// no skill, the plain-chat policy, #444), and
/// in Modes 1 and 2 every skill the runtime loads for the agent (`offer`,
/// #427), the strictest winning. Under `ask` each answer waits for B; so it
/// does under a `never` set since the task was admitted, which B then
/// approves or declines (a task already running is not ended by it).
#[must_use]
pub fn skill_needs_approval(
    current: Option<&Grant>,
    agent_id: &str,
    skill_id: Option<&str>,
    mode: Mode,
    offer: &AgentOffer,
) -> bool {
    current.and_then(|g| g.agent(agent_id)).is_some_and(|a| {
        let Ok(named) = owner_policy(a, mode, offer, skill_id) else {
            return true;
        };
        !matches!(
            with_loaded_skills(a, mode, offer, named),
            Ok(SkillPolicy::Auto)
        )
    })
}

/// Why a follow-up message to an existing task is refused, as a JSON-RPC
/// error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpRejection {
    /// A2A JSON-RPC error code.
    pub code: i64,
    /// `error.data.reason`, when one applies.
    pub reason: Option<TaskReason>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    New,
    Approved,
    /// The connector's own resubmission of an interrupted task: a Mode 2
    /// attempt has no key yet (it asks A for one before it starts).
    AutoResubmit,
    /// A task that waited behind an earlier one in its context, about to
    /// start ([`recheck_after_wait`]); `approved`: B approved it.
    Waited {
        approved: bool,
    },
}

impl Stage {
    /// The task is admitted already: it counts against the concurrency
    /// limit, and its input was checked.
    fn admitted(self) -> bool {
        matches!(self, Self::Approved | Self::Waited { .. })
    }

    /// B approved the task (a skill that is `ask` lets it run).
    fn approved(self) -> bool {
        matches!(self, Self::Approved | Self::Waited { approved: true })
    }
}

/// Check the parts of a new task's sidecar that are bad params rather than a
/// policy question: `grant_revision` must be 1 to 2^53 − 1 (larger integers
/// have no canonical form and cannot be audited), and the requested caps
/// must be in range (`wall_clock_s` 1 to 2,592,000, `turns` 1 to 100,000).
///
/// The connector calls this right after parsing the sidecar and before
/// [`admit`]; a failure is answered with JSON-RPC `-32602` and no task is
/// created ([task-lifecycle.md §
/// Admission](../../../docs/protocol/task-lifecycle.md#admission)). For the
/// raw sidecar JSON, [`batonly_core::jcs::check_integers`] bounds every
/// integer before typed parsing. [`admit`] runs this check too and reports a
/// failure in [`Admission::invalid_params`], so a caller that skips it still
/// gets the `-32602` answer (and a rejection), never a panic.
///
/// # Errors
///
/// `-32602` with no reason.
pub fn check_request(request: &TaskRequest) -> Result<(), FollowUpRejection> {
    let bad = || FollowUpRejection {
        code: JSONRPC_INVALID_PARAMS,
        reason: None,
    };
    if !(1..=MAX_SAFE_INTEGER).contains(&request.grant_revision) {
        return Err(bad());
    }
    if request
        .caps
        .as_ref()
        .is_some_and(|c| !c.violations("/task/caps").is_empty())
    {
        return Err(bad());
    }
    Ok(())
}

/// The status text of B's decline without a note, at the task's start
/// ([`resolve_approval`]). The desktop app tells it from a note B wrote by
/// this exact text (apps/desktop/src/lib/declineNote.ts
/// `CONNECTOR_DECLINED_DETAIL`): change both together.
pub const APPROVAL_DENIED_DETAIL: &str = "B declined the task";

/// The status text of a `mode3_not_own_device` refusal or cancel.
pub const MODE3_NOT_OWN_DEVICE_DETAIL: &str = "mode 3 runs only between a person's own devices, and B's connector does not have this pair marked as an own device";

fn reject(reason: TaskReason, detail: impl Into<String>) -> Decision {
    Decision::Reject {
        reason,
        detail: detail.into(),
    }
}

/// Decide a new task against the connector's **current** grant (`current`,
/// looked up by `request.grant_id`; `None` when there is none), in the order
/// task-lifecycle.md § Admission gives. The first failing step decides.
///
/// A skill marked `ask` does not stop the remaining checks: a task that
/// would be rejected anyway is rejected without asking B.
#[must_use]
pub fn admit(
    current: Option<&Grant>,
    request: &TaskRequest,
    ctx: &AdmissionContext<'_>,
) -> Admission {
    if let Err(e) = check_request(request) {
        let (reason, detail) = if (1..=MAX_SAFE_INTEGER).contains(&request.grant_revision) {
            (TaskReason::CapsExceedGrant, "requested caps out of range")
        } else {
            (TaskReason::GrantUnknown, "grant_revision out of range")
        };
        return Admission {
            decision: reject(reason, detail),
            evaluated_revision: None,
            send_current_grant: false,
            invalid_params: Some(e),
            starter: None,
        };
    }
    evaluate(current, request, ctx, Stage::New)
}

/// [`admit`] for the connector's automatic resubmission of an interrupted
/// task (task-lifecycle.md § Resubmission): the same steps against the
/// **current** grant, except that a Mode 2 request without a credential is
/// not refused for it, since the new attempt asks A for a key
/// (`credential.request`, `missing`) before it starts. A credential that is
/// present is checked as usual.
#[must_use]
pub fn admit_auto_resubmission(
    current: Option<&Grant>,
    request: &TaskRequest,
    ctx: &AdmissionContext<'_>,
) -> Admission {
    if let Err(e) = check_request(request) {
        return Admission {
            decision: reject(TaskReason::CapsExceedGrant, "requested caps out of range"),
            evaluated_revision: None,
            send_current_grant: false,
            invalid_params: Some(e),
            starter: None,
        };
    }
    evaluate(current, request, ctx, Stage::AutoResubmit)
}

/// Check a task that waited `SUBMITTED` behind an earlier task in its
/// runtime context (#449; up to days) against the **current** grant
/// before it starts, as at admission: the grant may have been revoked,
/// expired or narrowed meanwhile. Steps 1 to 6 (the grant, the agent, the
/// skill, the mode, the caps, the Mode 2 key); not step 7, the concurrency
/// limit and its input (it was admitted with them). Of its Mode 2 key, the
/// provider and format are checked (as for a first key A sends later),
/// not the time left, which the wait's own rules renew; a task without a
/// key yet asks for one. Caps the grant now lowers below the task's end
/// it `caps_exceed_grant`, as on B's approval. `approved_by_b`: B
/// approved the task at its start, so a skill that is `ask` lets it run;
/// otherwise a skill that is now `ask` gives [`Decision::NeedsApproval`],
/// and one that is now `never` `skill_denied`.
#[must_use]
pub fn recheck_after_wait(
    current: Option<&Grant>,
    request: &TaskRequest,
    ctx: &AdmissionContext<'_>,
    approved_by_b: bool,
) -> Admission {
    let mut a = evaluate(
        current,
        request,
        ctx,
        Stage::Waited {
            approved: approved_by_b,
        },
    );
    // A was told about any newer revision at admission.
    a.send_current_grant = false;
    a
}

/// Decide what happens when a task waiting in `AUTH_REQUIRED` gets B's
/// answer (or times out). `approval_deadline` is the one recorded when the
/// task entered the wait ([`Decision::NeedsApproval`]): an answer at or after
/// it ends the task with `approval_timeout`, whatever B answered and whatever
/// the current revision's `timeouts.approval_s` now says.
///
/// Otherwise, on approval the grant is checked again against the **current**
/// revision (steps 1 to 6; the task already counts towards the concurrency
/// limit and its input was already checked): the grant may have been
/// revoked, expired or changed while B was deciding, and A's Mode 2 key may
/// be about to expire. A skill that is now `auto` or still `ask` counts as
/// approved; one that is now `never` is denied.
#[must_use]
pub fn resolve_pending_approval(
    current: Option<&Grant>,
    request: &TaskRequest,
    ctx: &AdmissionContext<'_>,
    outcome: ApprovalOutcome,
    approval_deadline: Timestamp,
) -> Admission {
    let outcome = if approval_deadline_passed(approval_deadline, ctx.now) {
        ApprovalOutcome::TimedOut
    } else {
        outcome
    };
    #[allow(deprecated)] // the deadline is applied above
    resolve_approval(current, request, ctx, outcome)
}

/// Whether the approval wait that ends at `approval_deadline` (from
/// [`Decision::NeedsApproval`]) is over at `now`.
#[must_use]
pub fn approval_deadline_passed(approval_deadline: Timestamp, now: Timestamp) -> bool {
    now >= approval_deadline
}

/// Decide what happens when a task waiting in `AUTH_REQUIRED` gets B's
/// answer (or times out), **without** checking the approval deadline.
///
/// On approval the grant is checked again against the **current** revision
/// (steps 1 to 6; the task already counts towards the concurrency limit and
/// its input was already checked): the grant may have been revoked, expired
/// or changed while B was deciding, and A's Mode 2 key may be about to
/// expire. A skill that is now `auto` or still `ask` counts as approved; one
/// that is now `never` is denied.
#[deprecated(
    note = "ignores the approval deadline; use resolve_pending_approval with the deadline from NeedsApproval"
)]
#[must_use]
pub fn resolve_approval(
    current: Option<&Grant>,
    request: &TaskRequest,
    ctx: &AdmissionContext<'_>,
    outcome: ApprovalOutcome,
) -> Admission {
    let rejected = |reason, detail: &str| Admission {
        decision: reject(reason, detail),
        evaluated_revision: current.map(|g| g.revision),
        send_current_grant: false,
        invalid_params: None,
        starter: None,
    };
    match outcome {
        ApprovalOutcome::Denied => rejected(TaskReason::ApprovalDenied, APPROVAL_DENIED_DETAIL),
        ApprovalOutcome::TimedOut => {
            rejected(TaskReason::ApprovalTimeout, "B did not answer in time")
        }
        ApprovalOutcome::Approved => {
            let mut a = evaluate(current, request, ctx, Stage::Approved);
            // A was already told about any newer revision at admission.
            a.send_current_grant = false;
            a
        }
    }
}

/// Whether a task that entered `AUTH_REQUIRED` at `entered_at` has run out
/// of approval time at `now` under `grant`.
///
/// This reads `approval_s` from `grant`, which may be a later revision than
/// the one that set the deadline; use [`approval_deadline_passed`] with the
/// deadline from [`Decision::NeedsApproval`].
#[deprecated(note = "uses the current revision's approval_s; use approval_deadline_passed")]
#[must_use]
pub fn approval_timed_out(grant: &Grant, entered_at: Timestamp, now: Timestamp) -> bool {
    now >= entered_at.plus_seconds(secs(grant.timeouts.approval_s))
}

/// Whether a task that entered `INPUT_REQUIRED` at `entered_at` has run out
/// of input time at `now` under `grant` (`input_timeout`).
#[must_use]
pub fn input_timed_out(grant: &Grant, entered_at: Timestamp, now: Timestamp) -> bool {
    now >= entered_at.plus_seconds(secs(grant.timeouts.input_s))
}

fn secs(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Check a follow-up message (an answer to `INPUT_REQUIRED`) to a task
/// admitted under `task_grant_id` for agent `task_agent_id`, against the
/// **current** grant.
///
/// - No such grant, or the sender is not its requester: `-32001`
///   (the task is not one the sender may see).
/// - Grant revoked: `-32602` with `grant_revoked`.
/// - The current revision no longer shares the task's agent: `-32602` with
///   `agent_not_shared` (conservative reading; see the PR's spec questions).
///
/// Expiry does not stop follow-ups: tasks already running continue to the
/// end within their caps (grant.md § Lifecycle).
///
/// # Errors
///
/// The JSON-RPC error to answer with.
pub fn check_follow_up(
    current: Option<&Grant>,
    sender: &DeviceId,
    task_grant_id: &Uuid7,
    task_agent_id: &str,
) -> Result<(), FollowUpRejection> {
    let Some(g) = current.filter(|g| &g.grant_id == task_grant_id && &g.requester == sender) else {
        return Err(FollowUpRejection {
            code: JSONRPC_TASK_NOT_FOUND,
            reason: None,
        });
    };
    if g.status == GrantStatus::Revoked {
        return Err(FollowUpRejection {
            code: JSONRPC_INVALID_PARAMS,
            reason: Some(TaskReason::GrantRevoked),
        });
    }
    if g.agent(task_agent_id).is_none() {
        return Err(FollowUpRejection {
            code: JSONRPC_INVALID_PARAMS,
            reason: Some(TaskReason::AgentNotShared),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // one linear admission sequence
fn evaluate(
    current: Option<&Grant>,
    req: &TaskRequest,
    ctx: &AdmissionContext<'_>,
    stage: Stage,
) -> Admission {
    // Step 1: the grant exists for this sender, is not revoked, not expired.
    let Some(grant) = current.filter(|g| g.grant_id == req.grant_id && g.requester == req.sender)
    else {
        return Admission {
            decision: reject(TaskReason::GrantUnknown, "no such grant for this sender"),
            evaluated_revision: None,
            send_current_grant: false,
            invalid_params: None,
            starter: None,
        };
    };
    let send_current_grant = req.grant_revision != grant.revision;
    let done = |decision| Admission {
        decision,
        evaluated_revision: Some(grant.revision),
        send_current_grant,
        invalid_params: None,
        starter: None,
    };
    if grant.status == GrantStatus::Revoked {
        return done(reject(TaskReason::GrantRevoked, "the grant was revoked"));
    }
    if grant.is_expired_at(ctx.now) {
        return done(reject(TaskReason::GrantExpired, "the grant has expired"));
    }
    // A revision B never issued: A's state is ahead of B's. Conservative:
    // refuse, and resend the current grant so A resynchronises.
    if req.grant_revision > grant.revision {
        return done(reject(
            TaskReason::GrantUnknown,
            format!(
                "grant revision {} is newer than the current revision {}",
                req.grant_revision, grant.revision
            ),
        ));
    }

    // Step 2: the agent is in the grant.
    let Some(agent) = grant.agent(&req.agent_id) else {
        return done(reject(
            TaskReason::AgentNotShared,
            "this agent is not shared with you",
        ));
    };

    // Mode 3: step 4's first part and its own-device part come before the
    // skill, so a pair B does not hold (or an agent with no Mode 3) learns
    // nothing of the template's skills from the answer.
    if req.mode == Mode::AHostsExecution
        && let Some(d) = mode_allowed(agent, req, ctx)
    {
        return done(d);
    }

    // Step 3: the skill. The task's own policy first (with no skill, the
    // plain-chat policy, #444), then the loaded skills, then skill_unknown.
    let skill = req.skill_id.as_deref();
    let listed = skill.and_then(|s| agent.skills.get(s).copied());
    let named = match owner_policy(agent, req.mode, ctx.offer, skill) {
        Ok(p) => p,
        Err(d) => return done(d),
    };
    if named == SkillPolicy::Never {
        let off = skill.is_some_and(|s| owner_switched_off(req.mode, ctx.offer, s));
        return done(match (skill, listed) {
            (Some(_), _) if off => reject(TaskReason::SkillDenied, "this skill is not shared"),
            (None, _) => reject(TaskReason::PlainChatDenied, "plain chat is not shared"),
            (Some(_), Some(_)) => reject(TaskReason::SkillDenied, "this skill is not shared"),
            (Some(_), None) => reject(
                TaskReason::SkillDenied,
                "skills not listed in the grant are not shared",
            ),
        });
    }
    let policy = match with_loaded_skills(agent, req.mode, ctx.offer, named) {
        Ok(p) => p,
        Err(d) => return done(d),
    };
    // A skill runs where the card says (`runs_in`): a Mode 3 task names
    // one of the template's, any other task one the shared agent loads or
    // the requester's copy carries (#44). On a per-requester agent the
    // carried set is authoritative: a skill switched on after the grant was
    // issued is not carried and gets `skill_unknown`, never an approval
    // that cannot be honoured or an admission with no skill text.
    if let Some(s) = skill {
        let known = if req.mode == Mode::AHostsExecution {
            ctx.offer.mode3_skills.contains(s)
        } else if ctx.offer.carried_unreadable {
            false
        } else if let Some(carried) = &ctx.offer.carried_skills {
            carried.contains(s)
                || (carried.is_empty() && listed.is_some() && ctx.offer.skills.contains(s))
        } else {
            ctx.offer.skills.contains(s)
        };
        if !known {
            return done(reject(
                TaskReason::SkillUnknown,
                "the agent has no such skill",
            ));
        }
    }
    let needs_approval = policy == SkillPolicy::Ask && !stage.approved();

    // Starter tasks (starter-tasks.md § 4.2, rules 4 to 6s). A new task is a
    // starter candidate when it is a Mode 1 task on an agent whose grant has
    // a starter policy and whose connector can run Mode 2. A task already
    // admitted (approved, or waited) is one only when its stored record has
    // a `starter` block, and then it is always evaluated as one: a Mode 1
    // task without it never becomes one because the grant gained `starter`.
    let starter_policy = agent.starter_policy();
    let starter_task = req.mode == Mode::BHosts
        && match stage {
            Stage::New => starter_policy.is_some() && ctx.offer.modes.contains(&Mode::APaysTokens),
            Stage::Approved | Stage::Waited { .. } => ctx.starter.stored,
            Stage::AutoResubmit => false,
        };
    if starter_task && stage.admitted() && starter_policy.is_none() {
        // The grant dropped `starter` while the task waited.
        return done(reject(
            TaskReason::StarterUnavailable,
            "starter tasks are no longer offered for this agent",
        ));
    }

    // Step 4, and its second part for Mode 3 (own devices). A starter
    // candidate skips the mode checks for Mode 1 only.
    if !starter_task && let Some(d) = mode_refusal(grant, agent, req, ctx) {
        return done(d);
    }

    // Steps 5 and 6: caps and the Mode 2 credential.
    let starter_caps = starter_policy.filter(|_| starter_task);
    let effective_caps = match caps_and_credential(grant, agent, req, ctx, stage, starter_caps) {
        Ok(c) => c,
        Err(d) => return done(d),
    };
    // Rule 6: a credential on a starter candidate is invalid params.
    if starter_task && stage == Stage::New && req.credential.is_some() {
        return Admission {
            decision: reject(
                TaskReason::ModeNotAllowed,
                "a starter task carries no credential",
            ),
            evaluated_revision: Some(grant.revision),
            send_current_grant,
            invalid_params: Some(FollowUpRejection {
                code: JSONRPC_INVALID_PARAMS,
                reason: None,
            }),
            starter: None,
        };
    }

    if !stage.admitted() {
        // Rule 6s, before the concurrency check: no unit left, then B's
        // side unavailable. Only for new admissions, so approvals and
        // queue re-evaluations never reserve again.
        if starter_task {
            let c = &ctx.starter;
            if c.remaining == 0 {
                return done(reject(
                    TaskReason::StarterUsedUp,
                    "no free tasks left on this agent",
                ));
            }
            if !c.configured || c.paused || c.key_failed || !c.day_fits || c.churn_wait {
                return done(reject(
                    TaskReason::StarterUnavailable,
                    "free tasks are not available now",
                ));
            }
        }
        // Step 7: concurrency.
        if ctx.open_tasks >= grant.concurrent_tasks {
            return done(reject(
                TaskReason::ConcurrencyLimit,
                "too many open tasks under this grant",
            ));
        }
        // Mode 3 connector-wide and per-peer limits (§ 7.7).
        if req.mode == Mode::AHostsExecution {
            if ctx.mode3.open >= ctx.mode3.max_concurrent {
                return done(reject(
                    TaskReason::ConcurrencyLimit,
                    "too many open mode 3 tasks on this connector",
                ));
            }
            if ctx.mode3.open_for_peer >= ctx.mode3.max_per_peer {
                return done(reject(
                    TaskReason::ConcurrencyLimit,
                    "too many open mode 3 tasks from this requester",
                ));
            }
        }
        if let Err(d) = check_input(req) {
            return done(d);
        }
    }

    // The "not available yet" refusal: a Mode 3 request that passed
    // everything but has served == false gets mode_not_allowed. This
    // keeps rules 4a-7 reachable and testable.
    if req.mode == Mode::AHostsExecution && !ctx.mode3.served {
        return done(reject(
            TaskReason::ModeNotAllowed,
            "mode 3 is not available yet",
        ));
    }

    let mut admission = if needs_approval {
        let approval_deadline = ctx.now.plus_seconds(secs(grant.timeouts.approval_s));
        done(Decision::NeedsApproval {
            effective_caps,
            approval_deadline,
        })
    } else {
        done(Decision::Admit { effective_caps })
    };
    if starter_task
        && !stage.admitted()
        && let Some(p) = starter_policy
    {
        admission.starter = Some(StarterGrant {
            of: p.tasks,
            cap_usd: p.spend_usd.clone(),
        });
    }
    admission
}

/// Step 4: the mode is allowed by the grant and offered by B's setup.
/// Its second part (mode3.md § 6 and § 14.2): Mode 3 runs only between a
/// person's own devices, so a pair B does not hold as own-device is
/// refused here, before anything of the request's Mode 3 parameters is
/// looked at (step 4a), and no grant or offer changes that.
fn mode_refusal(
    grant: &Grant,
    agent: &AgentGrant,
    req: &TaskRequest,
    ctx: &AdmissionContext<'_>,
) -> Option<Decision> {
    if let Some(d) = mode_allowed(agent, req, ctx) {
        return Some(d);
    }
    if req.mode != Mode::AHostsExecution {
        return None;
    }
    // Card checks independent of `served`.
    if ctx.mode3.template_problem.is_some() {
        return Some(reject(
            TaskReason::ModeNotAllowed,
            "mode 3 template check failed",
        ));
    }
    if !ctx.mode3.relay_stream {
        return Some(reject(
            TaskReason::ModeNotAllowed,
            "the relay does not advertise the stream feature",
        ));
    }
    // Rule 4a: the mode3 block against the card.
    if let Some(d) = mode3_block_check(grant, req, ctx) {
        return Some(d);
    }
    None
}

/// Step 4's first part (the grant and B's setup allow the mode) and, for
/// Mode 3, its own-device part. Own-device comes before B's own template
/// and relay state, before rule 4a and before any look at the block: a
/// pair B does not hold learns nothing else about this connector.
fn mode_allowed(
    agent: &AgentGrant,
    req: &TaskRequest,
    ctx: &AdmissionContext<'_>,
) -> Option<Decision> {
    if !agent.modes.contains(&req.mode) || !ctx.offer.modes.contains(&req.mode) {
        return Some(reject(
            TaskReason::ModeNotAllowed,
            format!("mode {} is not allowed for this agent", req.mode.number()),
        ));
    }
    if req.mode == Mode::AHostsExecution && !ctx.own_device {
        return Some(reject(
            TaskReason::Mode3NotOwnDevice,
            MODE3_NOT_OWN_DEVICE_DETAIL,
        ));
    }
    None
}

/// Rule 4a: check A's `mode3` sidecar block against the Agent Card's
/// sandbox. Every mismatch -> `mode3_mismatch` with a short detail naming
/// the field only (never echo A's values). `keep_s` is also held to the
/// grant's `mode3.max_keep_s`, when the grant sets one.
fn mode3_block_check(
    grant: &Grant,
    req: &TaskRequest,
    ctx: &AdmissionContext<'_>,
) -> Option<Decision> {
    let mismatch =
        |detail: &str| -> Decision { reject(TaskReason::Mode3Mismatch, detail.to_owned()) };
    let block = match &req.mode3 {
        Some(v) if !v.is_null() => v,
        _ => return Some(mismatch("mode3 block missing")),
    };
    let Ok(m3) = Mode3Request::from_sidecar(block) else {
        return Some(mismatch("mode3 block"));
    };
    let Some(card) = &ctx.offer.mode3 else {
        return Some(mismatch("card sandbox"));
    };
    // Image digest must equal the card's.
    if m3.image.digest_hex() != card.image.digest_hex() {
        return Some(mismatch("image"));
    }
    // Platform must be in the card's list.
    if !card.platforms.contains(&m3.platform) {
        return Some(mismatch("platform"));
    }
    // Resources: each within the card's. A card resource that is absent
    // means A's own setting decides: only the core minimums apply, and
    // from_sidecar already checked those.
    if card.resources.vcpus.is_some_and(|c| m3.resources.vcpus > c) {
        return Some(mismatch("resources.vcpus"));
    }
    if card
        .resources
        .memory_mib
        .is_some_and(|c| m3.resources.memory_mib > c)
    {
        return Some(mismatch("resources.memory_mib"));
    }
    if card
        .resources
        .disk_mib
        .is_some_and(|c| m3.resources.disk_mib > c)
    {
        return Some(mismatch("resources.disk_mib"));
    }
    // Egress: a subset of the card's.
    let card_egress: BTreeSet<&EgressEntry> = card.egress.iter().collect();
    for e in &m3.egress {
        if !card_egress.contains(e) {
            return Some(mismatch("egress"));
        }
    }
    // keep_s: `from_sidecar` already holds it to the core limit; the
    // grant's `mode3.max_keep_s`, when set, is B's own limit below it.
    if grant.mode3.is_some_and(|m| m3.keep_s > m.max_keep_s) {
        return Some(mismatch("keep_s"));
    }
    None
}

/// A skill the runtime loads for Modes 1 and 2 is in the model's context
/// whichever skill a task names (#427): its policy applies to every such
/// task for this agent, plain chat included. The strictest of `named` (the
/// task's own policy: the named skill's, the default, or with no skill the
/// plain-chat policy) and every loaded skill's policy; a refusal when that is
/// `never` because of a loaded skill. Other modes: `named`.
/// The owner's switches for a Mode 1 or 2 task, when any apply.
fn owner_view(
    mode: Mode,
    offer: &AgentOffer,
) -> Option<&Result<crate::owner_skills::OwnerView, String>> {
    if !matches!(mode, Mode::BHosts | Mode::APaysTokens) {
        return None;
    }
    offer.owner.as_ref()
}

/// Whether the owner's switches have `skill` off for this task.
fn owner_switched_off(mode: Mode, offer: &AgentOffer, skill: &str) -> bool {
    matches!(owner_view(mode, offer), Some(Ok(v)) if !v.on.contains(skill))
}

/// The policy for a task naming `skill` (`None`: a plain question), with
/// the owner's switches (C19; [`crate::owner_skills::OwnerView`]) read for
/// this card, so a switch reaches friends already admitted:
/// - a skill switched off is `never`, whatever the grant says;
/// - a skill switched on keeps the grant's own policy for it, and a grant
///   that does not name it its default (`auto`, `ask` or `never`): a switch
///   never lowers what a grant asks for;
/// - "Something else" off makes a plain question `never`, on `auto`; not
///   chosen, the grant decides;
/// - "Ask me before each task" on makes anything not `never` at least `ask`.
///
/// Mode 3 and a setup without switches: the grant alone.
///
/// # Errors
///
/// The switches could not be read: `skill_denied`.
fn owner_policy(
    agent: &AgentGrant,
    mode: Mode,
    offer: &AgentOffer,
    skill: Option<&str>,
) -> Result<SkillPolicy, Decision> {
    let Some(view) = owner_view(mode, offer) else {
        return Ok(agent.skill_policy(skill));
    };
    let Ok(v) = view else {
        return Err(reject(
            TaskReason::SkillDenied,
            "the owner's choices could not be read",
        ));
    };
    let p = match skill {
        Some(s) if !v.on.contains(s) => SkillPolicy::Never,
        Some(s) => match agent.skills.get(s).copied() {
            Some(p) => p,
            None => agent.default_skill_policy,
        },
        None => match v.something_else {
            Some(false) => SkillPolicy::Never,
            Some(true) => SkillPolicy::Auto,
            None => agent.plain_chat_policy(),
        },
    };
    Ok(
        if v.ask_each_task == Some(true) && p != SkillPolicy::Never {
            p.max(SkillPolicy::Ask)
        } else {
            p
        },
    )
}

fn with_loaded_skills(
    agent: &AgentGrant,
    mode: Mode,
    offer: &AgentOffer,
    named: SkillPolicy,
) -> Result<SkillPolicy, Decision> {
    if !matches!(mode, Mode::BHosts | Mode::APaysTokens) {
        return Ok(named);
    }
    // A loaded skill the owner switched off (or that was withdrawn) is
    // still in the agent's prompt until the next start: it counts as
    // `never`, so every card is refused until then. That fails closed, and
    // with no new card the quiet moment comes within the running cards'
    // time limits.
    let mut loaded_policies = Vec::new();
    for k in &offer.loaded {
        loaded_policies.push(owner_policy(agent, mode, offer, Some(k))?);
    }
    let loaded = loaded_policies.into_iter().max();
    if loaded == Some(SkillPolicy::Never) {
        return Err(reject(
            TaskReason::SkillDenied,
            "a skill this agent uses for every task is not shared with you",
        ));
    }
    Ok(loaded.map_or(named, |l| l.max(named)))
}

/// The wall-clock maximum the grant sets for `agent_id` (the agent's own
/// cap, else the grant's), if any.
#[must_use]
pub fn granted_wall_clock(grant: Option<&Grant>, agent_id: &str) -> Option<u64> {
    let g = grant?;
    g.agent(agent_id)?.max_caps(&g.caps).wall_clock_s
}

/// The wall-clock ceiling for a task to `agent` (`ceiling` the
/// connector's): for an agent offered as cards, at most
/// [`crate::daemon::pair_invite::ADMISSION_WALL_CLOCK_S`] (C28), so a card whose grant
/// sets no wall-clock cap gets an hour at most too.
#[must_use]
pub fn card_wall_clock_ceiling(agent: &AgentOffer, ceiling: Option<u64>) -> Option<u64> {
    if agent.cards().is_none() {
        return ceiling;
    }
    let most = crate::daemon::pair_invite::ADMISSION_WALL_CLOCK_S;
    Some(ceiling.map_or(most, |c| c.min(most)))
}

/// What [`apply_wall_clock_ceiling`] does with a task whose wall-clock
/// request is over the connector's ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverCeiling {
    /// Refuse it `caps_exceed_grant`: a new task, whose cap A chose.
    Refuse,
    /// Lower it to the ceiling: a task admitted before (its approval) or a
    /// new attempt of one (A's resubmission or the connector's own), whose
    /// cap is what the connector gave it under an earlier, higher ceiling
    /// (#231).
    Clamp,
}

/// A wall-clock cap lowered to the connector's ceiling
/// ([`OverCeiling::Clamp`]); the audit log records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallClockClamp {
    /// The cap the task asked for, seconds.
    pub from_s: u64,
    /// The ceiling it got instead, seconds.
    pub to_s: u64,
}

/// The connector's wall-clock ceiling (`connector.toml` `[caps]
/// default_wall_clock_s`) for a grant that sets no wall-clock maximum for
/// the agent: it is then the maximum. A task admitted (or waiting for
/// approval) with no wall-clock cap gets `ceiling`. One whose request asks
/// for more is rejected `caps_exceed_grant` under [`OverCeiling::Refuse`],
/// as it would be against a grant's own cap, and gets `ceiling` under
/// [`OverCeiling::Clamp`] (returned, for the audit log). The cap is never
/// raised. A grant that sets a wall-clock maximum is left to [`admit`],
/// which already held the request to it, however long it is. `None` leaves
/// the decision as it is.
pub fn apply_wall_clock_ceiling(
    decision: &mut Decision,
    grant: Option<&Grant>,
    agent_id: &str,
    ceiling: Option<u64>,
    over_ceiling: OverCeiling,
) -> Option<WallClockClamp> {
    let c = ceiling?;
    if granted_wall_clock(grant, agent_id).is_some() {
        return None;
    }
    let over = match decision {
        Decision::Admit { effective_caps } | Decision::NeedsApproval { effective_caps, .. } => {
            match effective_caps.wall_clock_s {
                None => {
                    effective_caps.wall_clock_s = Some(c);
                    return None;
                }
                Some(w) if w > c => {
                    if over_ceiling == OverCeiling::Clamp {
                        effective_caps.wall_clock_s = Some(c);
                        return Some(WallClockClamp { from_s: w, to_s: c });
                    }
                    w
                }
                Some(_) => return None,
            }
        }
        Decision::Reject { .. } => return None,
    };
    *decision = reject(
        TaskReason::CapsExceedGrant,
        format!(
            "requested caps exceed the grant: wall_clock_s {over} is over this connector's limit of {c} s for a grant with no wall-clock cap"
        ),
    );
    None
}

/// Admission steps 8 and 9: the message's size, and no text a person
/// can't see (tag characters, #152).
fn check_input(req: &TaskRequest) -> Result<(), Decision> {
    if req.inline_text_bytes > MAX_INLINE_TEXT_BYTES || req.has_raw_parts {
        return Err(reject(
            TaskReason::InputTooLarge,
            "inline text over 32 KiB or raw parts; send files as blobs",
        ));
    }
    if req.has_tag_chars {
        return Err(reject(
            TaskReason::InputHiddenText,
            "the message has Unicode tag characters (U+E0000-U+E007F), which hide text from B",
        ));
    }
    Ok(())
}

/// Admission steps 5 and 6: the effective caps, or the rejection.
fn caps_and_credential(
    grant: &Grant,
    agent: &AgentGrant,
    req: &TaskRequest,
    ctx: &AdmissionContext<'_>,
    stage: Stage,
    starter: Option<&AgentStarter>,
) -> Result<Caps, Decision> {
    let now = ctx.now;
    // Step 5: caps within the grant; Mode 2 needs spend_usd.
    let mut max = agent.max_caps(&grant.caps);
    if let Some(st) = starter {
        // A starter task is held to the agent's `starter.spend_usd`, not to
        // the grant's spend cap (rule 5).
        max.spend_usd = Some(st.spend_usd.clone());
    }
    let asked = req.caps.clone().unwrap_or_default();
    // Out-of-range values are bad params (check_request); if the caller did
    // not check, refuse them here rather than let a zero cap through.
    let out_of_range = asked.violations("/task/caps");
    if !out_of_range.is_empty() {
        let fields: Vec<String> = out_of_range.iter().map(ToString::to_string).collect();
        return Err(reject(
            TaskReason::CapsExceedGrant,
            format!("requested caps out of range: {}", fields.join("; ")),
        ));
    }
    let over = asked.exceeding(&max);
    if !over.is_empty() {
        return Err(reject(
            TaskReason::CapsExceedGrant,
            format!("requested caps exceed the grant: {}", over.join(", ")),
        ));
    }
    // A pays in Modes 2 and 3, so A must cap spend at more than zero: a
    // "0" cap is no budget at all, not a cap that admits the task.
    if matches!(req.mode, Mode::APaysTokens | Mode::AHostsExecution)
        && asked
            .spend_usd
            .as_ref()
            .is_none_or(|s| s.picodollars() == 0)
    {
        return Err(reject(
            TaskReason::CapsMissing,
            "modes 2 and 3 need a spend_usd cap above zero",
        ));
    }
    let mut effective_caps = asked.or(&max);
    if req.mode == Mode::BHosts && starter.is_none() {
        // O21: in Mode 1 the wall clock is enforced, and spend and turns
        // only where the Mode 1 proxy counts them (#284); the rest are left
        // out, which tells A they are not enforced.
        if !ctx.offer.mode1_caps.spend {
            effective_caps.spend_usd = None;
        }
        if !ctx.offer.mode1_caps.turns {
            effective_caps.turns = None;
        }
        if ctx.offer.mode1_caps.friends {
            effective_caps.spend_usd = Some(friends_card_limit(effective_caps.spend_usd.take()));
        }
    }
    // C28: a card runs at most `ADMISSION_WALL_CLOCK_S`, whatever its
    // grant allows; one with no cap gets it from the connector's ceiling
    // (`card_wall_clock_ceiling`).
    if ctx.offer.cards().is_some() {
        effective_caps.wall_clock_s = effective_caps
            .wall_clock_s
            .map(|w| w.min(crate::daemon::pair_invite::ADMISSION_WALL_CLOCK_S));
    }

    // Step 6: Mode 2/3 credential present, for an allowed provider, not
    // expiring soon. Uses the grant's `mode2` providers/formats for both
    // modes 2 and 3. A task that waited keeps its key's time under the
    // wait's own rules (renewed before it runs, or held for a renewal):
    // only its provider and format are checked, as for a first key A
    // sends later; one without a key yet (the connector's own
    // resubmission) asks for one.
    let waited = matches!(stage, Stage::Waited { .. });
    if matches!(req.mode, Mode::APaysTokens | Mode::AHostsExecution)
        && !(matches!(stage, Stage::AutoResubmit | Stage::Waited { .. })
            && req.credential.is_none())
    {
        let ok = match (&req.credential, &grant.mode2) {
            (Some(c), Some(m2)) => {
                m2.providers.contains(&c.provider)
                    && m2.formats.contains(&c.format)
                    && (waited || c.expires_at > now.plus_seconds(CREDENTIAL_MIN_REMAINING_S))
            }
            _ => false,
        };
        if !ok {
            return Err(reject(
                TaskReason::CredentialMissing,
                "no usable mode 2 or 3 key",
            ));
        }
    }
    Ok(effective_caps)
}

#[cfg(test)]
mod decline_note_tests {
    use super::{DECLINE_NOTE_MAX_CHARS, DeclineNote, DeclineNoteError};

    /// A note is trimmed; empty or white space is no note; line feeds and
    /// ordinary text (accents, CJK, emoji) pass as they are.
    #[test]
    fn decline_note_is_trimmed_and_plain_text_passes() {
        assert_eq!(DeclineNote::parse(""), Ok(None));
        assert_eq!(DeclineNote::parse("  \n "), Ok(None));
        let n = DeclineNote::parse("  Not today.\nTry Friday, café 東京 🙂  ")
            .unwrap()
            .unwrap();
        assert_eq!(n.as_str(), "Not today.\nTry Friday, café 東京 🙂");
    }

    /// 500 characters (not bytes) pass; 501 are refused with the count.
    #[test]
    fn decline_note_over_500_characters_is_refused() {
        let at = "é".repeat(DECLINE_NOTE_MAX_CHARS);
        assert!(at.len() > DECLINE_NOTE_MAX_CHARS);
        assert_eq!(
            DeclineNote::parse(&at).unwrap().unwrap().as_str(),
            at.as_str()
        );
        let over = "a".repeat(DECLINE_NOTE_MAX_CHARS + 1);
        assert_eq!(
            DeclineNote::parse(&over),
            Err(DeclineNoteError::TooLong {
                chars: DECLINE_NOTE_MAX_CHARS + 1
            })
        );
        // Trimmed first: white space around does not count.
        let padded = format!("  {}  ", "a".repeat(DECLINE_NOTE_MAX_CHARS));
        assert!(DeclineNote::parse(&padded).unwrap().is_some());
    }

    /// Control characters (a carriage return, a tab, an escape, NUL, C1),
    /// bidirectional controls, zero-width characters and tag characters
    /// are refused inside a note.
    #[test]
    fn decline_note_with_a_hidden_character_is_refused() {
        for bad in [
            "a\rb",
            "a\tb",
            "a\u{1b}[31mb",
            "a\0b",
            "a\u{9b}b",
            "a\u{202e}b",
            "a\u{2066}b",
            "a\u{200b}b",
            "a\u{feff}b",
            "a\u{e0041}b",
            "a\u{2028}b",
        ] {
            assert_eq!(
                DeclineNote::parse(bad),
                Err(DeclineNoteError::HiddenCharacter),
                "{bad:?}"
            );
        }
    }
}
