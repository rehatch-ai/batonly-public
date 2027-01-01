//! What A's app shows, in the protocol's own terms (`docs/protocol/`).
//!
//! These are view types for the app, not wire types: the real backend (relay,
//! envelopes, A2A JSON-RPC) builds them from what it receives. Names and values
//! follow the spec so the mapping stays one-to-one: task states are A2A v1.0's
//! (`task-lifecycle.md § States`), reasons are `errors.md § Task reasons`, and
//! [`DisplayStatus`] is the table in `task-lifecycle.md § Delivery states and
//! what A sees`. Caps come from `batonly-core`; when it grows the A2A task
//! types (#11, #14), the overlapping enums here should be replaced by those.

use batonly_core::grant::SkillPolicy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A2A v1.0 task state, as on the wire (`TASK_STATE_*`). Batonly adds none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskState {
    #[serde(rename = "TASK_STATE_SUBMITTED")]
    Submitted,
    #[serde(rename = "TASK_STATE_AUTH_REQUIRED")]
    AuthRequired,
    #[serde(rename = "TASK_STATE_WORKING")]
    Working,
    #[serde(rename = "TASK_STATE_INPUT_REQUIRED")]
    InputRequired,
    #[serde(rename = "TASK_STATE_COMPLETED")]
    Completed,
    #[serde(rename = "TASK_STATE_FAILED")]
    Failed,
    #[serde(rename = "TASK_STATE_CANCELED")]
    Canceled,
    #[serde(rename = "TASK_STATE_REJECTED")]
    Rejected,
}

impl TaskState {
    /// Terminal states are final: a task never leaves them.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }

    /// The first state a task can be in when B's connector answers `SendMessage`.
    #[must_use]
    pub fn is_initial(self) -> bool {
        matches!(self, Self::Submitted | Self::AuthRequired | Self::Rejected)
    }

    /// Whether `self -> next` is a transition of the table in
    /// `docs/dev/ui-contract.md § 2.5.2` (the diagram in `task-lifecycle.md
    /// § States`, its text, and the rows for the pending B-side
    /// changes). The mock backend refuses events that break it.
    #[must_use]
    pub fn can_move_to(self, next: Self) -> bool {
        use TaskState::{
            AuthRequired, Canceled, Completed, Failed, InputRequired, Rejected, Submitted, Working,
        };
        match (self, next) {
            // AUTH_REQUIRED -> FAILED is the mid-task approval timeout or denial, in the
            // text but not the diagram. INPUT_REQUIRED -> AUTH_REQUIRED: A's answer went
            // to the runtime, which then asked B (mid-task approval), seen without the
            // WORKING between. AUTH_REQUIRED -> SUBMITTED: B approved, and the task waits
            // behind an earlier open task of its conversation (#449, pending on B;
            // ui-contract.md § 2.5.2); SUBMITTED ->
            // SUBMITTED is the event that says it now waits so.
            // SUBMITTED -> FAILED is the start-window, missing-key and runtime-unavailable
            // failures. WORKING -> WORKING is the event after a restart where the runtime
            // still knew the task (`reattached`).
            (Submitted | InputRequired, AuthRequired | Working | Failed | Canceled)
            | (Submitted, Submitted)
            | (AuthRequired, Submitted | Working | Rejected | Canceled | Failed)
            | (Working, InputRequired | AuthRequired | Completed | Failed | Canceled | Working) => {
                true
            }
            _ => false,
        }
    }
}

/// Per-envelope delivery state for A's request, at the relay (`relay.md`),
/// plus the A-local outcome before the relay has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// In A's outbox; the relay has not confirmed the push.
    Sending,
    /// The relay stored it; B's computer has not fetched it.
    Queued,
    /// B's connector received it.
    Delivered,
    /// B's connector acked it.
    Acked,
    /// The relay expired it before B fetched it (A-local reason `undelivered`).
    Expired,
}

/// What the inbox shows for a task: the one table in
/// `docs/dev/ui-contract.md § 2.5.3` (and `task-lifecycle.md § Delivery
/// states and what A sees`). The serialized codes are stable: a retired
/// code (`declined`, #386) is never reused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayStatus {
    /// The default only while a view is read without its derived fields
    /// (the store keeps none; [`TaskView::refresh_status`] sets it).
    #[default]
    Sending,
    WaitingForB,
    Delivered,
    NotDelivered,
    QueuedAtB,
    WaitingForApproval,
    Working,
    NeedsAnswer,
    Done,
    Failed,
    Interrupted,
    /// `FAILED` at a cap or the model key's limit (`cap_spend`,
    /// `cap_wall_clock`, `cap_turns`, `key_limit`).
    StoppedAtLimit,
    Canceled,
    /// `REJECTED` with `approval_denied`: B said no; also `FAILED` with
    /// it (B declined a mid-task approval).
    DeclinedByB,
    /// `REJECTED` with any other reason, and the A-local `request_refused`.
    /// Also read from the retired `declined` of views stored before #386
    /// (the store derives the status again on every read); never written
    /// as `declined`.
    #[serde(alias = "declined")]
    NotAccepted,
}

impl DisplayStatus {
    /// An English label. Deprecated (ui-contract.md § 1, Codes, not
    /// words): the front end labels `status` itself; this stays for the
    /// CLI and `status_label` until it does. Never holds B's text.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sending => "Sending",
            Self::WaitingForB => "Waiting for the other computer",
            Self::Delivered => "Delivered",
            Self::NotDelivered => "Not delivered",
            Self::QueuedAtB => "Queued at the other computer",
            Self::WaitingForApproval => "Waiting for the other computer to approve",
            Self::Working => "Working",
            Self::NeedsAnswer => "Needs your answer",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::StoppedAtLimit => "Stopped at your limit",
            Self::Canceled => "Canceled",
            Self::DeclinedByB => "Declined by the other computer",
            Self::NotAccepted => "Not accepted",
        }
    }

    /// [`Self::label`] through [`peer_words`] (C80): the four labels that
    /// name the other computer say what [`SHOW_PEER_NAME`] allows.
    #[must_use]
    pub fn label_for(self, peer_name: &str) -> String {
        match self {
            Self::WaitingForB => format!("Waiting for {}", peer_computer(peer_name)),
            Self::QueuedAtB => format!("Queued at {}", peer_words(peer_name)),
            Self::WaitingForApproval => format!("Waiting for {} to approve", peer_words(peer_name)),
            Self::DeclinedByB => format!("Declined by {}", peer_words(peer_name)),
            other => other.label().to_owned(),
        }
    }

    /// Combine the request's delivery state and the task state (if B answered yet).
    #[must_use]
    pub fn from_parts(
        delivery: DeliveryState,
        state: Option<TaskState>,
        reason: Option<&str>,
    ) -> Self {
        if let Some(state) = state {
            return match state {
                TaskState::Submitted => Self::QueuedAtB,
                TaskState::AuthRequired => Self::WaitingForApproval,
                TaskState::Working => Self::Working,
                TaskState::InputRequired => Self::NeedsAnswer,
                TaskState::Completed => Self::Done,
                TaskState::Failed => match reason {
                    // B said no to a mid-task approval. Its timeout (B made
                    // no decision) stays `failed`.
                    Some(reason::APPROVAL_DENIED) => Self::DeclinedByB,
                    // Resubmittable, A's move, side effects possible.
                    Some(reason::INTERRUPTED | reason::SANDBOX_UNAVAILABLE) => Self::Interrupted,
                    Some(
                        reason::CAP_SPEND
                        | reason::CAP_WALL_CLOCK
                        | reason::CAP_TURNS
                        | reason::KEY_LIMIT,
                    ) => Self::StoppedAtLimit,
                    _ => Self::Failed,
                },
                TaskState::Canceled => Self::Canceled,
                TaskState::Rejected if reason == Some(reason::APPROVAL_DENIED) => Self::DeclinedByB,
                TaskState::Rejected => Self::NotAccepted,
            };
        }
        // A-local: A ended it itself before B had it (Mode 3 between
        // devices that aren't both marked as the user's own). Ended, not
        // delivered, whatever the relay had confirmed.
        if reason == Some(reason::MODE3_NEEDS_OWN_DEVICE) {
            return Self::NotDelivered;
        }
        match delivery {
            DeliveryState::Sending => Self::Sending,
            DeliveryState::Queued => Self::WaitingForB,
            // A-local: B's connector failed taking it. Ended, not delivered.
            DeliveryState::Delivered | DeliveryState::Acked
                if reason == Some(reason::CONNECTOR_FAULT) =>
            {
                Self::Failed
            }
            DeliveryState::Delivered | DeliveryState::Acked => Self::Delivered,
            DeliveryState::Expired => Self::NotDelivered,
        }
    }

    /// Whether nothing more happens to a task in this status: it ended
    /// (or its request expired, or B's connector never took it).
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::NotDelivered
                | Self::Done
                | Self::Failed
                | Self::Interrupted
                | Self::StoppedAtLimit
                | Self::Canceled
                | Self::DeclinedByB
                | Self::NotAccepted
        )
    }

    /// Statuses that need A to look: the app notifies on these.
    #[must_use]
    pub fn wants_attention(self) -> bool {
        matches!(
            self,
            Self::NeedsAnswer
                | Self::Done
                | Self::Failed
                | Self::Interrupted
                | Self::StoppedAtLimit
                | Self::DeclinedByB
                | Self::NotAccepted
                | Self::NotDelivered
        )
    }

    /// [`Self::wants_attention`], and a task B's side ended: *Canceled*
    /// because B canceled it (`canceled_by_provider`), stopped sharing the
    /// agent (`grant_revoked`), paused sharing (`sharing_paused`) or
    /// withdrew its own-device mark for this computer
    /// (`mode3_not_own_device`, Mode 3), or B
    /// moved to a new device key
    /// (`peer_key_rotated`) or is moving to one (`provider_key_rotated`,
    /// #279); or A's outbox gave up a Mode 3 request that
    /// may have reached B (`send_abandoned`, A-local: A's doing, but not
    /// the user's, who has to send it again). An expired grant ends no running task
    /// (grant.md: they run to the end; new ones are *Not accepted*, which
    /// already wants attention), so it isn't here. A's own cancel
    /// doesn't need A to look. `peer_unpaired` is not decided here: either
    /// side can unpair, and the reason alone doesn't say which. The task's
    /// `reason_params.by` (`"self"` or `"peer"`) does, for tasks ended
    /// since #386; the caller adds it when B did (the desktop app decides
    /// it from the peer list). The `peer_key_rotated` rule holds only for
    /// A's own (A-local) reason: A never takes an A-local code from B.
    #[must_use]
    pub fn wants_attention_for(self, reason: Option<&str>) -> bool {
        self.wants_attention()
            || (self == Self::Canceled
                && matches!(
                    reason,
                    Some(
                        reason::CANCELED_BY_PROVIDER
                            | reason::GRANT_REVOKED
                            | reason::SHARING_PAUSED
                            | reason::PEER_KEY_ROTATED
                            | reason::PROVIDER_KEY_ROTATED
                            | reason::PEER_KEY_UNUSABLE
                            | reason::MODE3_NOT_OWN_DEVICE
                            | reason::SEND_ABANDONED
                    )
                ))
    }
}

/// Task reasons used by the app (`errors.md § Task reasons`). Reasons are open
/// strings: a code the app doesn't know is shown as the generic failure.
pub mod reason {
    pub const AWAITING_PROVIDER_APPROVAL: &str = "awaiting_provider_approval";
    pub const AWAITING_REQUESTER_INPUT: &str = "awaiting_requester_input";
    pub const APPROVAL_DENIED: &str = "approval_denied";
    pub const CANCELED_BY_REQUESTER: &str = "canceled_by_requester";
    pub const INTERRUPTED: &str = "interrupted";
    /// B's: a task sent while an earlier one in its conversation was still
    /// open waited too long for it and never started (FAILED,
    /// resubmittable). Per the pending B-side change (#449, pending).
    pub const CONTEXT_BUSY_TIMEOUT: &str = "context_busy_timeout";
    /// B's: the reply check held the agent's reply back (#846). FAILED,
    /// never resubmittable: A treats it so whatever B's `resubmittable`
    /// says ([`resubmittable_from_b`]).
    pub const REPLY_WITHHELD: &str = "reply_withheld";
    /// B's: the reply check could not run, so no reply was delivered
    /// (#846). FAILED, resubmittable.
    pub const REPLY_CHECK_UNAVAILABLE: &str = "reply_check_unavailable";
    pub const RUNTIME_ERROR: &str = "runtime_error";
    /// B's boxed agent needs its owner to sign in again: the sharing sign-in
    /// is missing, empty or unusable. FAILED, resubmittable.
    pub const SIGN_IN_REQUIRED: &str = "sign_in_required";
    pub const CAP_SPEND: &str = "cap_spend";
    pub const CAP_WALL_CLOCK: &str = "cap_wall_clock";
    pub const CAP_TURNS: &str = "cap_turns";
    /// The Mode 2 key's own limit was reached (the spend cap it was minted with).
    pub const KEY_LIMIT: &str = "key_limit";
    /// Mode 3: A's sandbox never became available for the attempt.
    pub const SANDBOX_UNAVAILABLE: &str = "sandbox_unavailable";
    pub const CAPS_EXCEED_GRANT: &str = "caps_exceed_grant";
    pub const APPROVAL_TIMEOUT: &str = "approval_timeout";
    pub const INPUT_TIMEOUT: &str = "input_timeout";
    pub const CONCURRENCY_LIMIT: &str = "concurrency_limit";
    pub const GRANT_EXPIRED: &str = "grant_expired";
    /// No such grant for this sender.
    pub const GRANT_UNKNOWN: &str = "grant_unknown";
    /// B's: `REJECTED` at admission because B changed how the agent is
    /// shared (its `isolation`) after A sent the task under the earlier
    /// grant revision (instances.md § 6.1, task-lifecycle.md rule 1b). Not
    /// resubmittable, no params; B sends the new grant and card first. A
    /// never sends it again by itself: its user does, knowingly.
    pub const GRANT_OUTDATED: &str = "grant_outdated";
    pub const UNDELIVERED: &str = "undelivered";
    /// A-local: B answered `SendMessage` with a JSON-RPC error; no task
    /// exists on B.
    pub const REQUEST_REFUSED: &str = "request_refused";
    /// A-local: B's connector failed taking the request (`-32603`); A may
    /// send it again.
    pub const CONNECTOR_FAULT: &str = "connector_fault";
    /// The pair was removed, by A or by B (pairing.md § Unpairing): the
    /// task can no longer be followed.
    pub const PEER_UNPAIRED: &str = "peer_unpaired";
    /// B moved to a new device key (pairing.md § Key rotation): the old key
    /// is treated as compromised, so tasks sent to it can no longer be
    /// followed.
    pub const PEER_KEY_ROTATED: &str = "peer_key_rotated";
    /// B's: its record of the pair is flagged unverified (a safety code
    /// check failed or did not finish there), so it takes no new task
    /// (`REJECTED`) and ends the open ones (`CANCELED`) until the two
    /// users compare safety words again. A takes it from B as it is.
    pub const PEER_UNVERIFIED: &str = "peer_unverified";
    /// B's: B couldn't seal to the key it has pinned for A, so it refused
    /// the task (`REJECTED`) or canceled it before it started (`CANCELED`).
    /// A learns it on a later reconciliation, once B can reach A again
    /// (A sent a newer key, or the two paired again), so A can send again.
    /// Not to be confused with `WhyNot::PeerKeyUnusable`, the same code
    /// the other way round: A can't use the key it has pinned for B, and
    /// the fix there is to pair again.
    pub const PEER_KEY_UNUSABLE: &str = "peer_key_unusable";
    /// B's (#279): B's connector is changing its own device key, so it
    /// ended the task (`CANCELED`). B's doing: A records it with
    /// `reason_params.by: "peer"`, as it records its own `peer_key_rotated`
    /// when it applies B's rotation (whichever comes first is the task's
    /// reason). Not A-only: B's word for B's own key change.
    pub const PROVIDER_KEY_ROTATED: &str = "provider_key_rotated";
    /// B's (#279): B's connector is changing its own device key, so it took
    /// no new task (`REJECTED`). A never sends it again by itself: its user
    /// does, later. No params.
    pub const PROVIDER_ROTATING: &str = "provider_rotating";

    /// A-local: B's ID for the task is longer than A takes (a task an
    /// earlier build stored), so nothing B sends about it is taken and A
    /// ended it.
    pub const TASK_ID_TOO_LONG: &str = "task_id_too_long";
    /// A-local (mode3.md § 14.2): Mode 3 runs only between a person's own
    /// devices. A offers and sends it only while A holds the pair as
    /// own-device and B's latest verified card says B does. As a task's
    /// outcome: a Mode 3 task still queued on A when either stopped being
    /// true (no state: nothing was sent), or an open one A canceled
    /// because A stopped holding the pair (`CANCELED`). Its
    /// `reason_params.missing` says which is missing ([`missing`]).
    pub const MODE3_NEEDS_OWN_DEVICE: &str = "mode3_needs_own_device";
    /// A-local: A's outbox gave up a queued Mode 3 request after a push of
    /// it got no answer, so the relay, and B, may hold it (mode3.md §
    /// 14.2): the task ends `CANCELED`, with a cancel by its message ID,
    /// never as `undelivered` (that one says B never saw it). Its
    /// `reason_params.cause` says why it was given up, as for
    /// `undelivered`: `"waited"`, `"refused"` or `"rotated"`.
    pub const SEND_ABANDONED: &str = "send_abandoned";
    /// B's: B treats the pair as verified but has not marked this device
    /// as its user's own, so it refused a Mode 3 task (`REJECTED`) or
    /// ended the open ones when the mark was withdrawn (`CANCELED`). A
    /// takes it from B as it is.
    pub const MODE3_NOT_OWN_DEVICE: &str = "mode3_not_own_device";

    /// The values of `missing` in the params of
    /// [`MODE3_NEEDS_OWN_DEVICE`]: which of the two devices has not marked
    /// the pair as its user's own.
    pub mod missing {
        /// This device does not hold the pair as own-device.
        pub const THIS_DEVICE: &str = "this_device";
        /// B's latest verified card does not say B holds it.
        pub const OTHER_DEVICE: &str = "other_device";
        /// Neither.
        pub const BOTH: &str = "both";
    }

    /// B's task reason for a task with no skill under a plain-chat policy of
    /// `never` (#444); A shows it as [`PLAIN_CHAT_NOT_ALLOWED`].
    pub const PLAIN_CHAT_DENIED: &str = "plain_chat_denied";

    /// A's own code for a send with no skill that plain chat refuses (#444).
    pub const PLAIN_CHAT_NOT_ALLOWED: &str = "plain_chat_not_allowed";

    /// Reasons only A's app sets (A-local outcomes and A's own ends of a
    /// pair). B can name them too (on B they mean something else, or
    /// nothing), so A never takes one from B: it would make A's app say,
    /// for instance, that B's safety code changed.
    pub const A_ONLY: [&str; 8] = [
        UNDELIVERED,
        REQUEST_REFUSED,
        CONNECTOR_FAULT,
        PEER_UNPAIRED,
        PEER_KEY_ROTATED,
        TASK_ID_TOO_LONG,
        MODE3_NEEDS_OWN_DEVICE,
        SEND_ABANDONED,
    ];

    /// The codes of B's command results (errors.md § B command results and
    /// errors): B's own tools branch on them, and A never sees them on a
    /// task. They are kept here so a code in that table and a code in A's
    /// reader cannot drift apart: a test compares this list with the table.
    /// Every one is a code A's [`from_b`] takes as sent.
    pub const B_COMMAND_CODES: [&str; 76] = [
        "lapsed",
        "queue_full",
        "superseded",
        "stale_revision",
        "command_failed",
        "unknown_command",
        "bad_request",
        "no_task_named",
        "unknown_task",
        "not_awaiting_approval",
        "wrong_state",
        "view_required",
        "view_changed",
        "files_not_shown",
        "unseen_not_acknowledged",
        "unknown_grant",
        "runtime_not_ready",
        "sharing_paused",
        "peer_unverified",
        "peer_key_unusable",
        "store_error",
        "audit_error",
        "grant_error",
        "revocation_in_progress",
        "rotation_under_way",
        "revoke_reason_reserved",
        "no_peer_named",
        "no_session_named",
        "check_not_in_browser",
        "unpairing_names_no_pin",
        "own_device_not_paired",
        "own_device_pair_ending",
        "own_device_pair_unverified",
        "own_device_old_safety_code",
        "own_device_record_unreadable",
        "own_device_pair_changed",
        "own_device_no_confirmation",
        "own_device_not_saved",
        "no_copies",
        "not_ended",
        "rotation_held",
        "has_open_tasks",
        "disk_low",
        "create_failed",
        "export_failed",
        "out_dir_unsafe",
        "instance_full",
        "mixed_payer",
        "mode_not_served",
        "starter_needs_a_paid",
        "starter_out_of_range",
        "starter_key_missing",
        "starter_not_kept",
        "starter_audit_failed",
        "starter_unknown_requester",
        "starter_unknown_agent",
        "starter_bad_budget",
        "starter_store_error",
        "mode2_model_without_zero_retention",
        "mode2_model_not_listed",
        "mode2_zero_retention_unknown",
        "not_confirmed",
        "busy",
        "preview_changed",
        "relay_unreachable",
        "relay_refused",
        "per_requester_copies_remain",
        "per_requester_not_served",
        "error",
        "config_invalid",
        "config_key_refused",
        "config_secret_refused",
        "config_write_failed",
        "skill_not_found",
        "skill_not_offerable",
        "skills_too_many",
    ];

    /// Whether `s` has the shape of a reason code: 1 to 64 bytes of `a-z`,
    /// `0-9` and `_`, starting with a letter.
    #[must_use]
    pub fn is_code(s: &str) -> bool {
        s.len() <= 64
            && s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    }

    /// A reason code B sent, as A takes it: `None` (no reason, the
    /// generic outcome of its state) for one that isn't shaped like a code
    /// or that only A's app may set ([`A_ONLY`]).
    #[must_use]
    pub fn from_b(code: &str) -> Option<&str> {
        // B's own refusal of a task with no skill (#444) is shown as A's
        // `plain_chat_not_allowed`, with the same copy (ui-contract.md § 2.5).
        if code == PLAIN_CHAT_DENIED {
            return Some(PLAIN_CHAT_NOT_ALLOWED);
        }
        (is_code(code) && !A_ONLY.contains(&code)).then_some(code)
    }

    /// The reason code B sent in a result or task metadata, as A takes it
    /// (#399): the `code` field first, else the older `reason` name B
    /// mirrors for one release. A `code` that is present but not code-shaped
    /// (or A-only) is no reason: the older name is not read in its place, so
    /// the two fields cannot disagree about which is taken. Anything else
    /// is [`from_b`]'s rule: an unknown code-shaped value is kept and reads
    /// as a plain failure.
    #[must_use]
    pub fn from_b_fields<'a>(code: Option<&'a str>, reason: Option<&'a str>) -> Option<&'a str> {
        from_b(code.or(reason)?)
    }

    /// The two fields B may carry its reason in, as JSON values (#399,
    /// #891): `code` when it is a string, else `reason` when that is. A
    /// `code` of any other type (number, null, object) is no code, so
    /// `reason` is read; a string `code` is taken as it is, whatever its
    /// shape, and `reason` is not read in its place (see [`from_b_fields`]).
    #[must_use]
    pub fn sent_field<'a>(
        code: Option<&'a serde_json::Value>,
        reason: Option<&'a serde_json::Value>,
    ) -> Option<&'a str> {
        code.and_then(serde_json::Value::as_str)
            .or_else(|| reason.and_then(serde_json::Value::as_str))
    }

    /// Whether A may offer to send the task again, from what B said
    /// (`resubmittable`) and the reason: a task whose reply B withheld is
    /// never offered again, whatever the wire says (a resubmission would
    /// only ask the same thing of the same skill).
    #[must_use]
    pub fn resubmittable_from_b(reason: Option<&str>, sent: Option<bool>) -> Option<bool> {
        if reason == Some(REPLY_WITHHELD) {
            return Some(false);
        }
        sent
    }

    /// A short explanation for A, for the reasons A can act on.
    /// Deprecated (ui-contract.md § 1, Codes, not words): the front end's
    /// catalogue words `reason` itself; this stays until it does.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one table of sentences
    pub fn explain(code: &str) -> Option<&'static str> {
        Some(match code {
            "awaiting_provider_approval" => {
                "The other computer has to approve this task before it starts."
            }
            "awaiting_requester_input" => "The agent asked you a question.",
            "grant_unknown" | "grant_revoked" | "grant_expired" => {
                "The other computer no longer shares agents with you under this grant. Ask them to share again, then send again."
            }
            "agent_not_shared" => "The other computer doesn't share this agent with you.",
            GRANT_OUTDATED => {
                "The other computer changed how this agent is shared. Check it and send again."
            }
            "skill_denied" | "skill_unknown" => "This skill isn't available to you.",
            // B's own refusal of a task with no skill (#444); A shows it as
            // its own `plain_chat_not_allowed`.
            "plain_chat_denied" | "plain_chat_not_allowed" => {
                "The other computer doesn't take plain questions for this agent. Choose a skill and send again."
            }
            "mode_not_allowed" => "The other computer doesn't allow this compute mode.",
            "starter_used_up" => {
                "You've used all of the other computer's free tasks on this agent."
            }
            "starter_unavailable" => {
                "The other computer's free tasks are paused for now. Try later, or use your own AI key."
            }
            "caps_exceed_grant" => "The caps you set are higher than the other computer allows.",
            "caps_missing" => "Mode 2 needs a spend cap.",
            "credential_missing" => "Mode 2 needs a model key; none arrived.",
            "concurrency_limit" => {
                "The other computer's limit on open tasks from you is reached. Try again later."
            }
            "input_too_large" => "The message is too large. Attach long text as a file.",
            "input_hidden_text" => {
                "The message has hidden Unicode tag characters (often from copied text), which the other computer's connector refuses. Remove them and send again."
            }
            "approval_denied" => "The other computer declined this task.",
            "approval_timeout" => "The other computer didn't answer in time.",
            "canceled_by_requester" => "You canceled this task.",
            "canceled_by_provider" => "The other computer canceled this task.",
            "sharing_paused" => {
                "The other computer has paused sharing for now. Try again once it resumes."
            }
            "interrupted" => {
                "The other computer restarted while the task ran. Side effects may repeat if you resubmit."
            }
            // #846. Neutral words until the wording catalogue has its own;
            // neither names a skill or says why.
            REPLY_WITHHELD => "The other computer held this reply back. It was not delivered.",
            REPLY_CHECK_UNAVAILABLE => {
                "The other computer couldn't check this reply, so it was not delivered. You can send it again."
            }
            "runtime_not_ready" => "The other computer's agent wasn't ready yet.",
            "runtime_error" => "The other computer's agent failed the task.",
            "sign_in_required" => {
                "The other computer's agent needs its owner to sign in again. Try again once they have."
            }
            "runtime_rate_limited" => {
                "The other computer's agent hit its own rate limit. Try again later."
            }
            "runtime_response_too_large" => {
                "The reply was too large. Ask for the output as a file."
            }
            "runtime_unavailable" => {
                "The other computer's agent isn't running. Try again once it is running."
            }
            "input_timeout" => "Your answer didn't arrive in time.",
            CONTEXT_BUSY_TIMEOUT => {
                "The other computer's agent was busy with your earlier task in this conversation for too long. Send it again."
            }
            "cap_spend" => "The spend cap was reached.",
            "cap_wall_clock" => "The time cap was reached.",
            "cap_turns" => "The turn cap was reached.",
            "key_limit" | "key_expired" | "key_revoked" | "upstream_budget" => {
                "The model key stopped working."
            }
            "undelivered" => {
                "The other computer was offline until the request expired. It never saw it. Send it again once that computer is on."
            }
            SANDBOX_UNAVAILABLE => {
                "The sandbox for this task stopped working or couldn't be reached. Keep this computer awake, check that sharing is running on the other computer, then send it again."
            }
            "mode3_mismatch" => {
                "The task no longer matches what the agent offers. Run `batonly task sync`, approve its sandbox again (`batonly agent mode3 approve`), then send the task again."
            }
            "request_refused" => {
                "The other computer's connector refused the request itself; no task was started."
            }
            "connector_fault" => {
                "The other computer's connector had a problem taking the request. You can send it again."
            }
            "peer_unpaired" => {
                "The pair was removed, so this task can no longer be followed. Results that arrived before are kept."
            }
            "peer_key_rotated" => {
                "The other computer's safety code changed (it moved to a new device key), so this task, sent to the old key, can no longer be followed."
            }
            PROVIDER_KEY_ROTATED => {
                "The other computer changed its device key, so it ended this task. If its safety code changed, re-check it first (see Devices), then send it again."
            }
            PROVIDER_ROTATING => {
                "The other computer was changing its device key, so it took no new task. Send it again later; if its safety code changed, re-check it first (see Devices)."
            }
            PEER_UNVERIFIED => {
                "The other computer's safety code changed; compare the safety words with them again (see Devices), then send again."
            }
            PEER_KEY_UNUSABLE => {
                "The other computer couldn't use this computer's encryption key, so this task never ran. That's fixed now, so you can send it again."
            }
            TASK_ID_TOO_LONG => {
                "The ID the other computer gave this task is longer than this app accepts, so the task can no longer be followed. Send it again as a new task."
            }
            MODE3_NEEDS_OWN_DEVICE => {
                "Mode 3 only works between your own devices, and the two haven't both been marked as yours. Run `batonly pair own` here and `batonly connector own` on the other computer, then send again."
            }
            MODE3_NOT_OWN_DEVICE => {
                "Mode 3 only works between your own devices, and the other computer hasn't marked this one as yours. Mark it there (`batonly connector own`), then send again."
            }
            SEND_ABANDONED => SEND_ABANDONED_WAITED,
            _ => return None,
        })
    }

    /// `send_abandoned` with `cause: "waited"` (also its words with no
    /// cause).
    const SEND_ABANDONED_WAITED: &str = "This couldn't be sent in time. The other computer may have received it, so it was canceled there. Send it again as a new task.";

    /// `undelivered` with `cause: "rotated"`: this computer changed its own
    /// device key before the relay took the request (#220).
    pub const UNDELIVERED_ROTATED: &str = "This computer moved to a new device key before this was sent, so it was dropped. Send it again once the other computer has re-checked this computer's new safety words.";

    /// `send_abandoned` with `cause: "rotated"`.
    pub const SEND_ABANDONED_ROTATED: &str = "This computer moved to a new device key before it could confirm this was sent, so it was given up here. The other computer may have received it. It ends it once it accepts this computer's new safety words; if it does not, the task may still run there. Send it again as a new task once the other computer has re-checked this computer's new safety words.";

    /// [`explain`], with the reason's `params` where they change the
    /// sentence: for `peer_unpaired` and `peer_key_rotated`, `by` says whose
    /// doing it was (`"self"`: A's own; `"peer"`: B's); for
    /// `mode3_needs_own_device`, `missing` says which device has not marked
    /// the pair; for `send_abandoned`, `cause` says why A's outbox gave it
    /// up.
    #[must_use]
    pub fn explain_for(
        code: &str,
        params: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<&'static str> {
        // With a cause, A's outbox gave it up itself: never the generic
        // "offline until it expired" sentence.
        if code == UNDELIVERED && params.contains_key("cause") {
            return Some(
                match params.get("cause").and_then(serde_json::Value::as_str) {
                    Some("refused") => {
                        "The other computer kept refusing messages from this computer, so this was dropped. Send it again later. If it keeps happening, check that you're still connected with the other computer in Devices."
                    }
                    Some("rotated") => UNDELIVERED_ROTATED,
                    _ => "This couldn't be sent in time, so it was dropped. Send it again.",
                },
            );
        }
        if code == SEND_ABANDONED {
            return Some(
                match params.get("cause").and_then(serde_json::Value::as_str) {
                    Some("refused") => {
                        "The other computer kept refusing messages from this computer. The request may have arrived earlier, so it was canceled. Send it again later."
                    }
                    Some("rotated") => SEND_ABANDONED_ROTATED,
                    _ => SEND_ABANDONED_WAITED,
                },
            );
        }
        let by = params.get("by").and_then(serde_json::Value::as_str);
        if code == MODE3_NEEDS_OWN_DEVICE {
            let which = params.get("missing").and_then(serde_json::Value::as_str);
            return Some(match which {
                Some(missing::THIS_DEVICE) => {
                    "Mode 3 only works between your own devices, and this computer hasn't marked the other computer as yours. Run `batonly pair own` here, then send again."
                }
                Some(missing::OTHER_DEVICE) => {
                    "Mode 3 only works between your own devices, and the other computer hasn't marked this one as yours. Run `batonly connector own` there, then send again."
                }
                Some(missing::BOTH) => {
                    "Mode 3 only works between your own devices, and neither computer has marked the other as yours. Run `batonly pair own` here and `batonly connector own` on the other computer, then send again."
                }
                _ => return explain(code),
            });
        }
        Some(match (code, by) {
            (PEER_UNPAIRED, Some("self")) => {
                "You unpaired the other computer, so this task can no longer be followed. Results that arrived before are kept."
            }
            (PEER_UNPAIRED, Some("peer")) => {
                "The other computer unpaired this computer, so this task can no longer be followed. Results that arrived before are kept."
            }
            (PEER_KEY_ROTATED, Some("self")) => {
                "This computer moved to a new device key, so the other computer ended this task, which was sent from the old key."
            }
            _ => return explain(code),
        })
    }

    /// B canceled the task.
    pub const CANCELED_BY_PROVIDER: &str = "canceled_by_provider";
    /// B revoked the grant: its open tasks end `CANCELED` with it.
    pub const GRANT_REVOKED: &str = "grant_revoked";
    /// B paused sharing ("Stop sharing now"): its running tasks end
    /// `CANCELED` with it, and new ones are refused until B resumes.
    pub const SHARING_PAUSED: &str = "sharing_paused";
}

/// Per-task caps (`grant.md § Caps`), from core: money is a [`batonly_core::types::Usd`]
/// decimal string, never a float.
pub use batonly_core::grant::Caps;

/// One shared skill from an Agent Card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `ask`: B approves each task at start (the task waits in `AUTH_REQUIRED`).
    pub needs_approval: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A stored summary without `plain_chat` reads as `ask`: the safe middle.
fn default_plain_chat() -> SkillPolicy {
    SkillPolicy::Ask
}

/// One skill card (C53, card.md § A card): its skill, its title (the
/// skill's name) and its sentence, and whether a file may go with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardOffer {
    pub id: String,
    pub title: String,
    pub sentence: Vec<SentencePart>,
    pub allows_file: bool,
}

/// A part of a card's sentence: words, or a gap the friend fills (`gap`
/// is its hint; `word` what the owner put in it, if anything).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentencePart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word: Option<String>,
}

/// What the Send dialog needs from one verified Agent Card (`agent-card.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSummary {
    /// Local key: `<peer>/<agent_id>`.
    pub key: String,
    pub peer_name: String,
    pub agent_id: String,
    pub name: String,
    pub description: String,
    /// `runtime.kind`, shown to A (`openclaw`, `hermes`, …).
    pub runtime: Option<String>,
    pub skills: Vec<Skill>,
    /// How many of the card's skills are not in `skills` because their ID
    /// is not a plain, short one or the card lists more than 64: a count
    /// only, never their names.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skills_dropped: u32,
    /// What a send with no skill ("just ask") takes in Modes 1 and 2 (#444,
    /// ui-contract.md § 2.3), already resolved: `auto` sends it, `ask` has
    /// B approve it first, `never` needs a skill chosen. The strictest of
    /// the grant's plain-chat policy and its policy for each skill the
    /// card lists as loaded for chat (#427).
    #[serde(default = "default_plain_chat")]
    pub plain_chat: SkillPolicy,
    /// The loaded skill that made `plain_chat` stricter than the grant's
    /// own plain-chat policy; none when the plain-chat policy itself is
    /// what applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_chat_limited_by: Option<String>,
    /// Offered compute modes. MVP implements 1 and 2.
    pub modes: Vec<u8>,
    pub default_mode: u8,
    /// Maximum caps under the grant.
    pub max_caps: Caps,
    /// When the grant behind this offer expires (ms since the epoch), if it does.
    /// Sending is refused from that moment, by A's own clock.
    pub grant_expires_at_ms: Option<i64>,
    pub accepts_files: bool,
    pub max_file_bytes: u64,
    /// `behaviour.cancel_stops_runtime`: worded into the cancel warning.
    pub cancel_stops_runtime: bool,
    /// B's safety code changed and A has not re-checked it yet, or the pair
    /// is flagged unverified (a *Doesn't match*, a failed or incomplete
    /// re-verification): shown, but nothing can be sent to it until a
    /// re-verification matches (pairing.md § Key rotation, § Re-verifying
    /// an existing pair).
    #[serde(default)]
    pub unverified: bool,
    /// A's Mode 3 offer for this agent (ui-contract.md § 2.6.1): present
    /// when Mode 3 is among `modes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3: Option<crate::mode3::view::Mode3Offer>,
    /// Why a Mode 3 entry the card and the grant both list is not offered:
    /// a fixed code per class of fault in the card's `sandbox`
    /// (`card_image_invalid`, `card_egress_invalid`, `card_egress_duplicate`,
    /// `card_egress_too_many`, `card_resources_invalid`,
    /// `card_sandbox_malformed`, `card_sandbox_invalid`, `card_mode3_twice`,
    /// `card_sandbox_missing`). Never B's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3_card_problem: Option<String>,
    /// Whether other people B shares this agent with can see A's
    /// conversations (instances.md § 6.1): the card's `isolation`, with a
    /// missing or unknown value read as [`Isolation::Shared`]. It describes
    /// Modes 1 and 2 only (a Mode 3 attempt is fresh whatever it says).
    #[serde(default)]
    pub isolation: Isolation,
    /// How long B keeps A's copy of the agent after access ends: the
    /// card's `retention`, for a `per_requester` agent only. `None` for a
    /// `shared` one, or when B's card states a value A can't use (then
    /// A promises no date).
    #[serde(default)]
    pub retention: Option<Retention>,
    /// When B deletes A's conversations with this agent if the grant
    /// simply runs out (RFC 3339 UTC): the grant's `expires_at` plus
    /// [`Retention::after_expiry_days`]. `None` for a grant without an
    /// expiry, a `shared` agent, or an unknown retention.
    #[serde(default)]
    pub kept_until: Option<String>,
    /// The card's `conversation_epoch` (12 lowercase hex), for a
    /// `per_requester` agent: it changes whenever B's copy of the agent
    /// for A is new. `None`: no signal (a `shared` card, an older
    /// connector, or a value of the wrong shape).
    #[serde(default)]
    pub conversation_epoch: Option<String>,
    /// B's free tasks for A on this agent (starter-tasks.md § 3.4): the
    /// grant's `starter` with the count from the latest card. `None`: the
    /// grant gives no free tasks here (absent, `tasks` 0, or an agent
    /// that isn't A-paid), whatever a card says; or the card has no
    /// usable count. The UI never shows the word "starter" (§ 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<StarterStatus>,
    /// The skill cards this agent offers (C53, card.md), as the friend's
    /// view draws them: each skill the grant allows (`auto` or `ask`) whose
    /// card entry has a sentence with at least one gap. Empty: no cards
    /// (an older card, or none lent). Untrusted text: shown as text only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<CardOffer>,
    /// The card's `card_revision` (a pass names the revision it was made
    /// from).
    #[serde(default)]
    pub card_revision: u64,
    /// Mode 3 between own devices (mode3.md § 14.2), when the grant and
    /// the card both list Mode 3: whether each device has marked the pair,
    /// and why Mode 3 is not offered when one has not. `None`: Mode 3 is
    /// not listed for this agent at all. `modes` holds 3 only while both
    /// are true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3_own_device: Option<Mode3OwnDevice>,
}

/// Whether Mode 3 may be offered for an agent, as far as the own-device
/// mark goes (mode3.md § 14.2): both devices must hold the pair as
/// own-device, and each says so for itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mode3OwnDevice {
    /// This device holds the pair as own-device: its user marked it, and
    /// the pair counts as verified with the current safety code.
    pub this_device: bool,
    /// B's latest verified card has `own_device: true` in its Mode 3
    /// entry. Information from B: it can hold Mode 3 back, and never sets
    /// this device's own mark.
    pub other_device: bool,
}

impl Mode3OwnDevice {
    /// Both devices hold the pair as own-device.
    #[must_use]
    pub fn both(self) -> bool {
        self.this_device && self.other_device
    }

    /// Why Mode 3 is not offered: [`WhyNot::Mode3NeedsOwnDevice`] unless
    /// both hold the pair.
    #[must_use]
    pub fn why_not(self) -> Option<WhyNot> {
        (!self.both()).then_some(WhyNot::Mode3NeedsOwnDevice)
    }

    /// Which device has not marked the pair ([`reason::missing`]), if one
    /// has not.
    #[must_use]
    pub fn missing(self) -> Option<&'static str> {
        match (self.this_device, self.other_device) {
            (true, true) => None,
            (false, true) => Some(reason::missing::THIS_DEVICE),
            (true, false) => Some(reason::missing::OTHER_DEVICE),
            (false, false) => Some(reason::missing::BOTH),
        }
    }

    /// The params of `mode3_needs_own_device`: `{missing}`. Empty when
    /// both hold the pair.
    #[must_use]
    pub fn params(self) -> Map<String, Value> {
        let mut params = Map::new();
        if let Some(m) = self.missing() {
            params.insert("missing".into(), Value::from(m));
        }
        params
    }
}

/// Where B runs a shared agent's Mode 1 and 2 tasks (instances.md § 6.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// A copy only this requester's tasks use.
    PerRequester,
    /// Other requesters' tasks may run in the same agent state. Also what
    /// a card without the field, or with a value A doesn't know, means.
    #[default]
    Shared,
}

impl Isolation {
    /// The card's value as A reads it: anything but `"per_requester"`
    /// (missing included) is [`Self::Shared`].
    #[must_use]
    pub fn from_card(value: Option<&str>) -> Self {
        if value == Some("per_requester") {
            Self::PerRequester
        } else {
            Self::Shared
        }
    }

    /// The stable code, as serialized.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerRequester => "per_requester",
            Self::Shared => "shared",
        }
    }
}

/// How long B keeps a requester's copy after access ends, in days
/// (instances.md § 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    /// After B revokes the grant (B's default 0: deleted once its tasks
    /// have drained). An unpairing deletes at once, whatever this says.
    pub after_revoke_days: u32,
    /// After the grant expires (B's default 30).
    pub after_expiry_days: u32,
}

impl Retention {
    /// The most days A takes from a card; more is a value A can't use
    /// (B's own settings range over 0–365).
    pub const MAX_DAYS: u32 = 3650;
}

/// B's free tasks for A on one agent, as A's app shows them before a send
/// (starter-tasks.md § 3.4, § 5): the policy is the grant's
/// `agents[].starter` (`of` and `spend_usd`); `used` is B's count from the
/// latest card (highest `card_revision`), reservations included. A hint:
/// B's admission decides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StarterStatus {
    /// Free tasks B has counted or reserved for A on this agent.
    pub used: u32,
    /// Free tasks the grant gives A on this agent (`starter.tasks`).
    pub of: u32,
    /// The spend cap of each free task, USD as the grant writes it
    /// (`starter.spend_usd`).
    pub spend_usd: String,
}

impl StarterStatus {
    /// Free tasks left: `of` minus `used`, never below zero (a grant
    /// revision can lower `of` under a count).
    #[must_use]
    pub fn remaining(&self) -> u32 {
        self.of.saturating_sub(self.used)
    }
}

/// "Free task `used` of `of`" on a task B admitted as a starter task
/// (starter-tasks.md § 3.4): `used` counts this task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStarter {
    /// This task's place among the free tasks, from 1.
    pub used: u32,
    /// The agent's `starter.tasks` in the grant revision the task was
    /// admitted under.
    pub of: u32,
}

/// A's own record that a task is one A paid for after B's free tasks ran
/// out (starter-tasks.md § 5): "You paid: <name>'s free tasks are used up",
/// or a task A's user chose to pay for ("Send again, you pay"). Set only
/// by A, in the commit that queues the task; nothing B sends sets or
/// clears it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaidInstead {
    /// The free task this sends again (a local task ID); `None` for a new
    /// task A sent at its own cost because none was left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of_task: Option<String>,
    /// `true`: A's "use my key automatically" setting sent it; `false`:
    /// the user chose it. Only an automatic one says "You paid".
    pub auto: bool,
}

/// A notice about one of B's agents, kept until A dismisses it
/// (ui-contract.md § 2.3, *Notices*). Codes, not words: the front end
/// words it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNotice {
    /// [`notice::AGENT_BECAME_SHARED`]; an open set.
    pub code: String,
    /// `{device_id, agent_id}`: B's device and its agent.
    pub params: Map<String, Value>,
    /// When the notice arose (RFC 3339 UTC).
    pub at: String,
}

/// Codes of [`AgentNotice`].
pub mod notice {
    /// The agent's card said `per_requester` and now says `shared` (or no
    /// longer says anything, an older connector): other people B shares
    /// it with may now see A's conversations with it.
    pub const AGENT_BECAME_SHARED: &str = "agent_became_shared";
}

/// One paired device, for the app's list of devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent facts the window shows
pub struct PeerView {
    /// The device ID.
    pub device_id: String,
    pub name: Option<String>,
    /// The relay host both devices use.
    pub relay_host: String,
    /// RFC 3339.
    pub paired_at: String,
    /// The six words last compared, space separated ("compared on
    /// <`verified_at`>"); empty when `safety_code_verified` is false (a
    /// device an invite link let in, whose stored placeholder is never
    /// shown). Showing them again is not a re-check.
    pub safety_code: String,
    pub status: PeerStatus,
    /// For [`PeerStatus::SafetyCodeChanged`]: the device ID it replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// How the code was made: `2` for the commit-then-reveal code, `1` for
    /// the old code (shown as "verified with the old code", with a prompt
    /// to re-verify that does not block use). `0` for a notice row.
    #[serde(default)]
    pub code_version: u8,
    /// When this device's user last tapped *Match* (RFC 3339); empty when
    /// `safety_code_verified` is false (no words compared) or for a notice
    /// row.
    #[serde(default)]
    pub verified_at: String,
    /// The device's pinned encryption key can't be used (nothing can be
    /// sealed to it; a pin an earlier build stored): nothing can be sent
    /// to it (`peer_key_unusable`) until it is unpaired and paired again,
    /// or it sends a newer key that can be used (its `identity.update` is
    /// still taken, and the new pin clears this).
    #[serde(default)]
    pub key_invalid: bool,
    /// Paired on an invite link (C53), not by comparing the six words: a
    /// six-word check is not what lifts a pause with it.
    #[serde(default)]
    pub joined_by_link: bool,
    /// Whether this device's user has compared (and matched) its safety
    /// words. False for a device an invite link let in, until a check
    /// matches: then there are no words and no matched date to show.
    #[serde(default)]
    pub safety_code_verified: bool,
    /// This device's user has marked the device as their own
    /// (pairing.md § Own devices), as its record says. Only this device's
    /// user sets and clears it; nothing received does. Shown wherever the
    /// pair is listed, with the control to withdraw it.
    #[serde(default)]
    pub own_device: bool,
    /// This device holds the pair as own-device: `own_device`, and the
    /// pair counts as verified with the current safety code (not flagged,
    /// no re-check owed, a key that can be used). Mode 3 needs this, and
    /// the other device's mark too.
    #[serde(default)]
    pub own_device_held: bool,
    /// Why the pair can't be marked now, if it can't: `peer_unverified`,
    /// `peer_old_code` (verified with the old code: re-verify first),
    /// `peer_key_unusable`, or `pair_unreadable` (the pair's record or
    /// this app's store can't be read). `None` for a notice row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_device_blocked: Option<String>,
    /// The mark was cleared for the user, and they have not set it again:
    /// `key_rotation` (the device moved to a new device key; it can be
    /// marked again once the safety words have been compared for the new
    /// key) or `no_match` (this device's user said the safety words
    /// don't match).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_device_cleared_by: Option<String>,
    /// Since when the device has been marked (RFC 3339), from this
    /// device's own-device history; `None` when it isn't marked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_device_since: Option<String>,
}

/// Where a pair stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerStatus {
    /// Paired and may be served: verified with the six words, or let in on
    /// an invite link with no words compared yet (`joined_by_link` and not
    /// `safety_code_verified`, whose `safety_code` and `verified_at` are
    /// empty).
    Paired,
    /// Paired, but flagged unverified: a *Doesn't match* or a failed or
    /// incomplete re-verification. Its agents are shown as unverified and
    /// nothing is sent to them until a re-verification matches; or unpair
    /// and pair again in person.
    Unverified,
    /// The device moved to a new key; its new safety code waits for A's
    /// re-check.
    SafetyCodeChanged,
    /// The other device unpaired this one (a notice until dismissed).
    UnpairedByPeer,
    /// A unpaired the device, but the relay refused the unpairing: it may
    /// not have received it (a notice until dismissed).
    UnpairUnconfirmed,
}

/// A file A attaches. The real backend uploads it as a blob (`envelope.md § Blobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub path: String,
    pub name: String,
    pub size: u64,
    /// base64url SHA-256 of the contents, once uploaded: a resubmission
    /// checks the file is still the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// A result artifact. Text inline; files are blob parts the backend has fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub name: String,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Where the backend stored a file artifact locally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    pub size: u64,
    /// The saved copy got `.txt` added to B's name (#605): its extension
    /// was not on the results allow list, or the name failed a check
    /// (`results::result_name`). Set when the results folder is saved; not
    /// set for the other changes a saved name may have (a path dropped,
    /// NFC, a `-2`). `Artifact::name` keeps B's name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub renamed: bool,
    /// A result file that can no longer be downloaded: B's computer
    /// changed its device key (which wipes what its old key uploaded on
    /// the relay, #279) or the pair was removed before it was. Recorded on
    /// the stored task when settling finds it gone, so it survives a
    /// restart (#958). Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
}

/// Latest cumulative usage record for a task (`usage.md`): highest `seq` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub seq: u64,
    pub is_final: bool,
    pub wall_clock_s: u64,
    pub turns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<String>,
    pub cost_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_hit: Option<String>,
    /// Whose key paid (the record's `payer`): `requester` is A's own key
    /// (Modes 2 and 3), `provider` is B's (Mode 1). Only a `requester`
    /// record is A's spend; an absent or unknown value (a view stored
    /// before this field) is not counted as A's.
    #[serde(default)]
    pub payer: Payer,
}

/// Whose key paid for a task's model calls (`usage.md`, `payer`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Payer {
    /// A's own key: A's spend.
    Requester,
    /// B's own key (Mode 1): B's spend, never A's.
    Provider,
    /// Not said, or a value this build doesn't know: not A's spend.
    #[default]
    #[serde(other)]
    Unknown,
}

impl Payer {
    /// The record's `payer` string; anything else is [`Payer::Unknown`].
    #[must_use]
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("requester") => Self::Requester,
            Some("provider") => Self::Provider,
            _ => Self::Unknown,
        }
    }
}

/// What a sentence says for the paired computer when it shows no name (C80,
/// rule K4: never a letter for a person or a computer).
pub const THE_OTHER_COMPUTER: &str = "the other computer";

/// Whether sentences show the paired computer's name ([`PeerRecord.name`]
/// of the peer store: the name the OTHER device announced in the pairing
/// handshake, untrusted text) or only [`THE_OTHER_COMPUTER`]. Dee's rule: no
/// sentence shows a name the other device sent about itself, so it is `false`;
/// the one switch if a name this person typed is ever kept (C80, #1743).
const SHOW_PEER_NAME: bool = false;

/// The paired computer in a sentence: [`THE_OTHER_COMPUTER`] or its cleaned name.
/// For "Waiting for {} to resubmit it".
#[must_use]
pub fn peer_words(peer_name: &str) -> String {
    if SHOW_PEER_NAME && let Some(name) = crate::cards::clean_device_name(peer_name) {
        return name;
    }
    THE_OTHER_COMPUTER.to_owned()
}

/// [`peer_words`] as a possessive: "the other computer's", or "Sam's".
#[must_use]
pub fn peer_words_of(peer_name: &str) -> String {
    format!("{}'s", peer_words(peer_name))
}

/// The paired computer as a computer: "the other computer", or "Sam's computer".
#[must_use]
pub fn peer_computer(peer_name: &str) -> String {
    if SHOW_PEER_NAME && let Some(name) = crate::cards::clean_device_name(peer_name) {
        return format!("{name}'s computer");
    }
    THE_OTHER_COMPUTER.to_owned()
}

/// What a view says after an amount that the other computer's key paid when
/// it has no name for the device.
pub const PAID_BY_PEER_FALLBACK: &str = THE_OTHER_COMPUTER;

impl Usage {
    /// The cost is known: a figure that parses, and not `cost_source:
    /// unknown` on a record B's key paid (an unpriced Mode 1 model, whose
    /// cost counts as zero but is never shown as `$0.00`). `unknown` is a
    /// Mode 1 value only (`usage.md`): on any other record the figure
    /// still stands.
    #[must_use]
    pub fn known_cost(&self) -> Option<batonly_core::types::Usd> {
        if self.cost_source == "unknown" && self.payer == Payer::Provider {
            return None;
        }
        self.cost_usd.as_deref()?.parse().ok()
    }

    /// What this record adds to A's own spend: its cost only when A's key
    /// paid (`payer: requester`). A record B's key paid, or one that
    /// doesn't say who paid, adds nothing to A's spend, caps or ceiling.
    #[must_use]
    pub fn requester_spend(&self) -> Option<batonly_core::types::Usd> {
        (self.payer == Payer::Requester)
            .then(|| self.known_cost())
            .flatten()
    }

    /// The cost, and who paid when it isn't A: A's own spend is a bare
    /// amount ("$0.0125"); B's reads "$0.40, paid by {peer}" (or "cost
    /// unknown, paid by {peer}" for an unpriced model); one that doesn't say
    /// who paid, "$0.40 (who paid is unknown)". `peer` is the device's name
    /// as the caller shows names, already made safe for where it goes; an
    /// empty one reads [`PAID_BY_PEER_FALLBACK`]. `None` when B reported
    /// no cost at all (Mode 1 without a proxy).
    #[must_use]
    pub fn cost_text_for(&self, peer: &str) -> Option<String> {
        let cost = if let Some(c) = self.known_cost() {
            format!("${c}")
        } else if self.cost_source == "unknown" || self.cost_usd.is_some() {
            "cost unknown".to_owned()
        } else {
            return None;
        };
        let peer = if peer.trim().is_empty() {
            PAID_BY_PEER_FALLBACK
        } else {
            peer
        };
        Some(match self.payer {
            Payer::Requester => cost,
            Payer::Provider => format!("{cost}, paid by {peer}"),
            Payer::Unknown => format!("{cost} (who paid is unknown)"),
        })
    }

    /// [`Self::cost_text_for`] with no name for the device ("paid by the other computer").
    #[must_use]
    pub fn cost_text(&self) -> Option<String> {
        self.cost_text_for("")
    }

    /// "3 turns, 12 s, $0.0125", or "3 turns, 12 s, $0.40, paid by {peer}"
    /// ([`Self::cost_text_for`]).
    #[must_use]
    pub fn summary_for(&self, peer: &str) -> String {
        let cost = self
            .cost_text_for(peer)
            .map(|c| format!(", {c}"))
            .unwrap_or_default();
        format!("{} turns, {} s{cost}", self.turns, self.wall_clock_s)
    }

    /// [`Self::summary_for`] with no name for the device.
    #[must_use]
    pub fn summary(&self) -> String {
        self.summary_for("")
    }
}

/// Who said what in the task's conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Me,
    Agent,
    /// B's side, not its agent: status messages from B's connector or
    /// runtime, and its error replies. Never shown as the app's own (#144).
    Peer,
    /// This app's own lines.
    System,
}

/// One line of the task's timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEntry {
    /// RFC 3339 UTC.
    pub at: String,
    pub speaker: Speaker,
    pub text: String,
}

/// Everything the inbox and the task view show for one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    /// A's local ID: the `messageId` of the first `SendMessage`. Known before B answers.
    pub local_id: String,
    /// B's A2A task ID, once the `SendMessage` response arrives. Opaque: never parsed.
    pub task_id: Option<String>,
    pub context_id: String,
    pub agent_key: String,
    pub agent_name: String,
    pub peer_name: String,
    pub skill_id: Option<String>,
    pub mode: u8,
    /// A's own caps for this attempt: what A asked for (for a
    /// resubmission, what earlier attempts left). A follow-up starts from
    /// these. What A enforces and shows is [`Self::effective_caps`].
    pub caps: Caps,
    /// B's effective caps for the task, from the newest event that carried
    /// valid ones (`caps` in the task metadata, grant.md § Caps): with B's
    /// wall-clock ceiling for a grant that sets none (#230). Informational
    /// only: they can tighten `caps`, never loosen them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b_caps: Option<Caps>,
    /// When B's wall clock for the task started (RFC 3339 UTC): the
    /// earliest of B's `wall_clock_started_at` and the times of its events past the
    /// start, never later than A's clock nor before A sent the attempt. A
    /// resubmission keeps the first attempt's (the wall clock runs from
    /// there, task-lifecycle.md § Resubmission).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_started_at: Option<String>,
    pub title: String,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub delivery: DeliveryState,
    pub state: Option<TaskState>,
    pub reason: Option<String>,
    /// The data the reason's words need (ui-contract.md § 2.5.1), recorded
    /// when the reason is set, so it survives the agent, grant or pair
    /// going away. `{}` when the reason has none. Values are data (money
    /// as decimal strings, times as RFC 3339, seconds, counts, codes),
    /// never words.
    #[serde(default)]
    pub reason_params: Map<String, Value>,
    /// What the task waits on, a code from B (an open set: `requester`,
    /// `provider`, `earlier_task`, …), kept only while the task is
    /// `SUBMITTED`, `AUTH_REQUIRED` or `INPUT_REQUIRED`. An unknown code
    /// reads as a generic wait. A-local `reverify` (any open state): its
    /// pair is flagged unverified, so its model key is held until a
    /// re-verification matches.
    pub waiting_on: Option<String>,
    /// Until about when the wait lasts, where B's connector knows a bound
    /// (`waiting_until`, RFC 3339 UTC: a payer switch's `applies_by`, a
    /// busy runtime's `wait_ends_at`; instances.md § 6.1). A hint, kept
    /// and cleared with [`Self::waiting_on`]; a value that isn't a valid
    /// time is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<String>,
    /// `TaskStatus.message`: the human-readable status from B's connector.
    pub status_message: Option<String>,
    pub resubmittable: Option<bool>,
    /// For an `interrupted` task: whether B's agent may still finish the
    /// lost turn by itself (`runtime_may_continue`, task-lifecycle.md §
    /// Resubmission). Then a resubmission very likely runs it twice (#173).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_may_continue: Option<bool>,
    /// Derived from `runtime_may_continue` and `updated_at`: while B's
    /// agent may still run the lost turn, until when A treats it as
    /// possibly running (`updated_at` + [`crate::requester::MAY_CONTINUE_FOR_MS`],
    /// RFC 3339 UTC); `None` otherwise (ui-contract.md § 2.5.8). B never
    /// says when such a turn ends: an estimate, not a promise. Never
    /// stored.
    #[serde(default)]
    pub may_continue_until: Option<String>,
    /// B's connector moved this task's conversation to a fresh runtime
    /// context (its runtime lost a turn that blocked the old one,
    /// task-lifecycle.md § Resubmission, *Runtime context*): the agent no
    /// longer has the conversation's earlier turns. From
    /// `context_restarted: true` in the Batonly metadata of any event or
    /// snapshot of the task; never cleared once set.
    #[serde(default)]
    pub context_restarted: bool,
    /// When A last heard that the task's turn still runs (#408): B's
    /// connector sends a content-free heartbeat (`beat`) about once a
    /// minute while a `WORKING` task's turn runs. RFC 3339 UTC, the
    /// heartbeat's own time but never later than A's clock when it arrived;
    /// it only moves forward. `None` before the first; kept once the task
    /// ended. "Working, last sign of life N s ago".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sign_of_life_at: Option<String>,
    /// B's connector saw the turn of this ended task end after it had said
    /// the turn might go on (`turn_ended: true`, #408): `runtime_may_continue`
    /// is cleared then, and the turn "finished by itself". Sticky.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_ended: bool,
    /// The agent card's `conversation_epoch` when A sent this task (its
    /// copy of B's agent then, instances.md § 6.1); `None` when the card
    /// had none, or for a task sent before A recorded it. B's own
    /// resubmission keeps its predecessor's. The conversation's newest
    /// task's is what a follow-up compares with the current card
    /// ([`TaskActions::follow_up_starts_fresh`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_epoch: Option<String>,
    /// The agent card's `isolation` when A sent this task, recorded with
    /// [`Self::conversation_epoch`]; `None` when A held no card for the
    /// agent, or for a task sent before A recorded it. A change of it
    /// either way starts the conversation fresh on B (instances.md § 6.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    /// "Free task n of N": B admitted this as one of its free (starter)
    /// tasks and says which (`starter` in the task's Batonly metadata,
    /// starter-tasks.md § 3.4). `None` for any other task. Set from the
    /// first valid value on any event or snapshot; never changed or
    /// cleared by a later one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<TaskStarter>,
    /// This task is one A paid for in place of a free one (A3): a "Send
    /// again, you pay" or an automatic resend. A's own record only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_instead: Option<PaidInstead>,
    /// Why "use my key automatically" did not pay for this refused free task
    /// (A's own note, a code): `daily_limit` (the rolling 24 h total would
    /// be passed) or `not_sent` (the automatic send failed). The user's own
    /// "Send again, you pay" is still there. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pay_note: Option<String>,
    /// The grant A sent this task under (its `grant_id`); `None` for a
    /// task sent before A recorded it. B's own resubmission keeps its
    /// predecessor's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// The local task this follows up in its conversation (#174), if any;
    /// a resend of this one stays in that conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_of: Option<String>,
    /// The local ID of the attempt this one resubmits
    /// (task-lifecycle.md § Resubmission), by A or by B's connector.
    #[serde(default)]
    pub resubmit_of: Option<String>,
    /// This attempt was resubmitted: a newer task has `resubmit_of`
    /// pointing here. It can't be resubmitted again. Cleared once every
    /// newer attempt is REJECTED (B never ran them and keeps this one
    /// resubmittable, #139), so it can be resubmitted again then.
    #[serde(default)]
    pub resubmitted: bool,
    pub artifacts: Vec<Artifact>,
    pub usage: Option<Usage>,
    /// The provider's own final figure for what this attempt's keys spent
    /// (M2-05, ui-contract.md § 2.8): USD as a decimal string, like
    /// `usage.cost_usd`. A's own reading from OpenRouter, summed over the
    /// keys A minted for the attempt that reached B, never taken from
    /// anything B sent. Present only once final: the attempt has ended,
    /// and every such key is deleted with a settled read, none counted at
    /// more than its read; then it stays. Absent
    /// until then, and for good when it can't be final (a key A could not
    /// read to the end) or the attempt has no key of A's (Mode 1). Only
    /// for an attempt A's keys pay for (Modes 2 and 3). Set by A's key
    /// housekeeping ([`crate::requester::Requester::note_provider_figures`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_figure: Option<String>,
    pub timeline: Vec<TimelineEntry>,
    /// What A dropped or cut from this task to keep it within its limits
    /// ([`crate::bounds`]); left out when nothing was.
    #[serde(default, skip_serializing_if = "crate::bounds::Trimmed::is_empty")]
    pub trimmed: crate::bounds::Trimmed,
    /// Local folder where results were saved, once `COMPLETED`.
    pub results_dir: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Increases on every change to this task. Updates can reach a UI out of
    /// order (an event racing a command's reply), so a UI keeps the highest.
    pub version: u64,
    /// Derived: what the inbox shows. Kept in the view so the UI never re-derives it.
    /// Never stored: the store derives it again on every read, so a code
    /// another build doesn't know can't make a task unreadable.
    #[serde(default)]
    pub status: DisplayStatus,
    /// English label for `status`. Deprecated (ui-contract.md § 1): goes
    /// once the front end labels every status. Never stored either.
    #[serde(default)]
    pub status_label: String,
    /// Derived: what A can do with the task now, and why not
    /// (ui-contract.md § 2.5.8). [`Self::refresh_status`] fills it from
    /// the task alone; the backend adds what it knows of the pair, the
    /// grant and the conversation ([`Self::refresh_actions`]).
    #[serde(default)]
    pub actions: TaskActions,
    /// When `actions` were computed: rises each time the backend computes
    /// them with what it knows beyond the task. A view whose `actions_rev`
    /// is lower carries older actions than one the UI holds, whatever its
    /// `version`: the UI keeps the newer actions. 0: from the task alone.
    #[serde(default)]
    pub actions_rev: u64,
    /// The `version` of the task `actions` were computed from: at least
    /// this view's own `version` (a command's reply carries the actions of
    /// the task as stored then, which may be newer). The UI keeps the
    /// actions with the highest (`actions_version`, `actions_rev`)
    /// ([`Self::actions_key`]), so it never shows actions of an older
    /// task than the fields it shows.
    #[serde(default)]
    pub actions_version: u64,
    /// Derived: A's Mode 3 state of the task (ui-contract.md § 2.6), from
    /// A's attempt records; `None` for another mode and before any attempt
    /// exists. Never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3: Option<crate::mode3::view::TaskMode3>,
}

impl TaskView {
    /// Record a change: bump `version` and recompute the derived status.
    pub fn touch(&mut self) {
        self.version += 1;
        self.refresh_status();
    }

    /// Recompute `status`, `status_label` and `actions` (from the task
    /// alone) after any change.
    pub fn refresh_status(&mut self) {
        self.status = DisplayStatus::from_parts(self.delivery, self.state, self.reason.as_deref());
        self.status_label = self.status.label_for(&self.peer_name);
        self.may_continue_until = self.may_continue_end();
        self.refresh_actions(&ActionFacts::default());
    }

    /// Whether B said its agent may still run this task's turn and the
    /// task ended so that it could (`runtime_may_continue` on a `FAILED`
    /// `interrupted` or a `CANCELED` `sharing_paused` / `canceled_*`): a
    /// cap or key stop can't go on. The rule of the `runtime_may_continue`
    /// fact, which applies it to the conversation's newest task.
    #[must_use]
    pub fn may_still_run_turn(&self) -> bool {
        self.runtime_may_continue == Some(true)
            && matches!(self.state, Some(TaskState::Canceled | TaskState::Failed))
            && self.reason.as_deref().is_some_and(|r| {
                r == reason::INTERRUPTED
                    || r == reason::SHARING_PAUSED
                    || r.starts_with("canceled_")
            })
    }

    /// Until when A treats B's agent as possibly still running this
    /// task's lost turn: `updated_at` + [`crate::requester::MAY_CONTINUE_FOR_MS`]
    /// while [`Self::may_still_run_turn`] (ui-contract.md § 2.5.8).
    fn may_continue_end(&self) -> Option<String> {
        if !self.may_still_run_turn() {
            return None;
        }
        let at = self
            .updated_at
            .parse::<batonly_core::types::Timestamp>()
            .ok()?;
        let ms = u64::try_from(at.unix_millis()).ok()?;
        Some(crate::clock::rfc3339(
            ms.saturating_add(crate::requester::MAY_CONTINUE_FOR_MS),
        ))
    }

    /// Recompute `actions` with `facts`, what the backend knows beyond the
    /// task itself.
    pub fn refresh_actions(&mut self, facts: &ActionFacts) {
        self.actions = self.actions_with(facts);
        self.actions_version = self.version;
    }

    /// How new this view's `actions` are: the task version they were
    /// computed from, then when (`actions_rev`). Of two views of a task, the
    /// UI keeps the actions of the one with the higher key.
    #[must_use]
    pub fn actions_key(&self) -> (u64, u64) {
        (self.actions_version, self.actions_rev)
    }

    /// Set the reason (and the params its words need), clearing the old
    /// reason's params. Setting the same reason again keeps the params
    /// recorded when it was first set, unless `params` brings some.
    pub fn set_reason(&mut self, reason: Option<String>, params: Map<String, Value>) {
        if reason == self.reason && params.is_empty() {
            return;
        }
        self.reason = reason;
        self.reason_params = params;
    }

    /// The params of a cap reason that the task itself holds: the
    /// effective cap that was hit (`limit`), ui-contract.md § 2.5.1.
    /// Empty for any other reason, or when no such cap is known.
    #[must_use]
    pub fn cap_reason_params(&self, reason: Option<&str>) -> Map<String, Value> {
        let caps = self.effective_caps();
        let limit = match reason {
            Some(reason::CAP_SPEND | reason::KEY_LIMIT) => caps
                .spend_usd
                .as_ref()
                .and_then(|u| serde_json::to_value(u).ok()),
            Some(reason::CAP_WALL_CLOCK) => caps.wall_clock_s.map(Value::from),
            Some(reason::CAP_TURNS) => caps.turns.map(Value::from),
            _ => None,
        };
        let mut params = Map::new();
        if let Some(l) = limit {
            params.insert("limit".into(), l);
        }
        params
    }

    /// Whether the task ended from A's point of view (its [`DisplayStatus`]
    /// is final): a terminal state, an expired request, or a request B's
    /// connector failed to take.
    #[must_use]
    pub fn has_ended(&self) -> bool {
        DisplayStatus::from_parts(self.delivery, self.state, self.reason.as_deref()).is_final()
    }

    /// Whether this attempt is one B or A may run again: B marked it
    /// resubmittable, and it is `FAILED` on B or B's connector never took
    /// it (`connector_fault`). Newer attempts aside.
    pub(crate) fn is_resubmittable_kind(&self) -> bool {
        self.resubmittable == Some(true)
            && match self.state {
                Some(TaskState::Failed) => self.task_id.is_some(),
                None => self.reason.as_deref() == Some(reason::CONNECTOR_FAULT),
                _ => false,
            }
    }

    /// `actions` given `facts`: for each action, allowed, or the first row
    /// of the `why_not` table (ui-contract.md § 2.5.8, in table order)
    /// that applies to it.
    #[must_use]
    pub fn actions_with(&self, f: &ActionFacts) -> TaskActions {
        use WhyNot as W;
        // The rows shared by resubmit, follow_up and send_again, in order.
        let reach = [
            (f.peer_unpaired, W::PeerUnpaired),
            (f.peer_unverified, W::PeerUnverified),
            (f.peer_key_unusable, W::PeerKeyUnusable),
            (f.grant_revoked, W::GrantRevoked),
            (f.grant_expired, W::GrantExpired),
            (f.agent_not_shared, W::AgentNotShared),
        ];
        let offline_with_files = f.offline && !self.attachments.is_empty();
        // A task that never started behind an open earlier one would only
        // wait and time out again while the conversation is still busy.
        let busy =
            f.conversation_busy && self.reason.as_deref() == Some(reason::CONTEXT_BUSY_TIMEOUT);
        let resubmit_rows = |offline_with_files: bool, busy: bool| {
            ActionState::first(reach.into_iter().chain([
                (f.mode3_needs_own_device, W::Mode3NeedsOwnDevice),
                (f.mode_not_allowed, W::ModeNotAllowed),
                (self.resubmitted, W::AlreadyResubmitted),
                (f.conversation_moved_on, W::ConversationMovedOn),
                (!self.is_resubmittable_kind(), W::NotResubmittable),
                (f.max_attempts, W::MaxAttempts),
                (f.wall_clock_used_up, W::WallClockUsedUp),
                (f.spend_used_up, W::SpendUsedUp),
                (busy, W::ConversationBusy),
                (offline_with_files, W::OfflineWithFiles),
            ]))
        };
        let resubmit = resubmit_rows(offline_with_files, busy);
        // Re-runnable but for a blocker that passes (the connection, a busy
        // conversation): a follow-up now would still take that away for
        // good (the conversation moved on), so it waits as for one allowed
        // now.
        let resubmittable_later = resubmit_rows(false, false).allowed;
        let send_again = ActionState::first(reach.into_iter().chain([
            (f.mode3_needs_own_device, W::Mode3NeedsOwnDevice),
            (f.mode_not_allowed, W::ModeNotAllowed),
            (!self.has_ended(), W::NotEnded),
            (self.state == Some(TaskState::Completed), W::HasResult),
            (self.resubmitted, W::AlreadyResubmitted),
            (offline_with_files, W::OfflineWithFiles),
        ]));
        // A follow-up continues B's conversation: an ended task B never
        // took (no state from B) has none to continue.
        let follow_up = ActionState::first(reach.into_iter().chain([
            (!self.has_ended(), W::NotEnded),
            (self.resubmitted, W::AlreadyResubmitted),
            (resubmittable_later, W::CanResubmit),
            (self.state.is_none(), W::NoConversation),
            (f.b_may_resubmit, W::BMayResubmit),
            (f.conversation_busy, W::ConversationBusy),
            (f.runtime_may_continue, W::RuntimeMayContinue),
        ]));
        TaskActions {
            // An answer and a cancel go to the task's device too: neither
            // can be sealed to a key that can't be used.
            answer: ActionState::first([
                (f.peer_key_unusable, W::PeerKeyUnusable),
                (!self.can_answer(), W::NotWaiting),
            ]),
            cancel: ActionState::first([
                (f.peer_key_unusable, W::PeerKeyUnusable),
                (!self.can_cancel(), W::AlreadyEnded),
            ]),
            resubmit,
            send_again,
            follow_up,
            reveal_results: ActionState::first([(self.results_dir.is_none(), W::NoResults)]),
            follow_up_starts_fresh: f.follow_up_starts_fresh,
        }
    }

    /// The caps that hold for the task: each field the tighter of A's own
    /// ([`Self::caps`]) and B's ([`Self::b_caps`]). A's Mode 2 keys and
    /// spend checks use these.
    #[must_use]
    pub fn effective_caps(&self) -> Caps {
        match &self.b_caps {
            Some(b) => self.caps.tighter(b),
            None => self.caps.clone(),
        }
    }

    /// When B's connector stops the task for its wall-clock cap (RFC 3339
    /// UTC), once B has started it and a wall-clock cap holds.
    #[must_use]
    pub fn wall_clock_ends_at(&self) -> Option<String> {
        let start = self
            .wall_clock_started_at
            .as_deref()?
            .parse::<batonly_core::types::Timestamp>()
            .ok()?;
        let cap = i64::try_from(self.effective_caps().wall_clock_s?).ok()?;
        let end = u64::try_from(start.plus_seconds(cap).unix_millis()).ok()?;
        Some(crate::clock::rfc3339(end))
    }

    /// Whether the task needs A to look, so the app notifies: its status
    /// does, or B ended it ([`DisplayStatus::wants_attention_for`]). For
    /// `peer_unpaired` and `peer_key_rotated`, `reason_params.by` says
    /// whose doing it was: B's (`"peer"`) notifies, A's own (`"self"`)
    /// doesn't. A `peer_key_rotated` without it is A's own A-local record
    /// from before #386: B's rotation.
    #[must_use]
    pub fn wants_attention(&self) -> bool {
        let by = self.reason_params.get("by").and_then(Value::as_str);
        match (self.status, self.reason.as_deref()) {
            (DisplayStatus::Canceled, Some(reason::PEER_KEY_ROTATED)) => by != Some("self"),
            (DisplayStatus::Canceled, Some(reason::PEER_UNPAIRED)) => by == Some("peer"),
            // A's own doing, or B's card no longer saying B marked the
            // pair: shown on the task, never a notification (what the
            // other device says about the mark never raises one).
            (_, Some(reason::MODE3_NEEDS_OWN_DEVICE)) => false,
            _ => self.status.wants_attention_for(self.reason.as_deref()),
        }
    }

    /// A can answer only while the agent waits on A.
    #[must_use]
    pub fn can_answer(&self) -> bool {
        self.state == Some(TaskState::InputRequired)
    }

    /// Whether the task ended `COMPLETED` with a reply that ends with a
    /// question (#182): its last text result, else the agent's last line.
    /// The agent asked something but did not wait for the answer (OpenClaw
    /// always ends its turn so; Hermes does when it leaves out its
    /// `[INPUT_REQUIRED]` marker), so A can only answer with a follow-up in
    /// the same conversation (#174). A hint, not a state: the text is B's
    /// agent's, and a question at the very end is all it checks.
    #[must_use]
    pub fn ended_with_question(&self) -> bool {
        if self.state != Some(TaskState::Completed) {
            return false;
        }
        let reply = self
            .artifacts
            .iter()
            .rev()
            .find_map(|a| a.text.as_deref())
            .or_else(|| {
                self.timeline
                    .iter()
                    .rev()
                    .find(|e| e.speaker == Speaker::Agent)
                    .map(|e| e.text.as_str())
            });
        reply.is_some_and(ends_with_question)
    }

    /// A can cancel any task that is not terminal, including before B
    /// answered; not one whose request expired, that B's connector
    /// failed to take (`connector_fault`: no task exists on B), or that A
    /// ended before it was sent (`mode3_needs_own_device`).
    #[must_use]
    pub fn can_cancel(&self) -> bool {
        match self.state {
            Some(s) => !s.is_terminal(),
            None => {
                self.delivery != DeliveryState::Expired
                    && self.reason.as_deref() != Some(reason::CONNECTOR_FAULT)
                    && self.reason.as_deref() != Some(reason::MODE3_NEEDS_OWN_DEVICE)
            }
        }
    }
}

/// Why an action is not allowed now (ui-contract.md § 2.5.8): one code per
/// disabled action, the first row of the contract's table that applies.
/// The variants are in table order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhyNot {
    PeerUnpaired,
    PeerUnverified,
    /// The device's pinned encryption key can't be used: nothing can be
    /// sent to it, not even an answer or a cancel.
    PeerKeyUnusable,
    GrantRevoked,
    GrantExpired,
    /// The grant no longer shares the task's agent, or A holds no grant
    /// from the device.
    AgentNotShared,
    /// A Mode 3 task, and this device does not hold the pair as
    /// own-device or B's card does not say B does (mode3.md § 14.2).
    /// A-local. Which device is missing: `AgentSummary.mode3_own_device`
    /// and `PeerView.own_device_held`.
    #[serde(rename = "mode3_needs_own_device")]
    Mode3NeedsOwnDevice,
    /// The grant still shares the agent, but no longer in the task's mode.
    ModeNotAllowed,
    NotWaiting,
    AlreadyEnded,
    NotEnded,
    HasResult,
    AlreadyResubmitted,
    ConversationMovedOn,
    NotResubmittable,
    MaxAttempts,
    WallClockUsedUp,
    SpendUsedUp,
    CanResubmit,
    /// B never took the task (its request expired, or B's connector failed
    /// taking it): there is no conversation on B to continue.
    NoConversation,
    BMayResubmit,
    ConversationBusy,
    RuntimeMayContinue,
    OfflineWithFiles,
    NoResults,
}

/// One action: allowed, or why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionState {
    pub allowed: bool,
    pub why_not: Option<WhyNot>,
}

impl Default for ActionState {
    /// Not allowed, for no stated reason: only in a view read without its
    /// actions (the store derives them again on every read).
    fn default() -> Self {
        Self {
            allowed: false,
            why_not: None,
        }
    }
}

impl ActionState {
    pub const ALLOWED: Self = Self {
        allowed: true,
        why_not: None,
    };

    /// Not allowed for the first blocker that holds, else allowed.
    fn first(rows: impl IntoIterator<Item = (bool, WhyNot)>) -> Self {
        rows.into_iter()
            .find(|(holds, _)| *holds)
            .map_or(Self::ALLOWED, |(_, w)| Self {
                allowed: false,
                why_not: Some(w),
            })
    }
}

/// What A can do with a task now (ui-contract.md § 2.5.8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskActions {
    pub answer: ActionState,
    pub cancel: ActionState,
    pub resubmit: ActionState,
    /// Edit and send again (ui-contract.md § 2.12.2).
    pub send_again: ActionState,
    pub follow_up: ActionState,
    pub reveal_results: ActionState,
    /// A follow-up would start a fresh conversation on B: the agent's
    /// card now says another `isolation`, or names another copy
    /// (`conversation_epoch`), than when the conversation's newest task B
    /// ran was sent (instances.md § 6.1). Modes 1 and 2 only. A hint for
    /// the follow-up action, whether or not it is allowed now. False when
    /// that isn't known: then only `context_restarted` on the follow-up
    /// says so, after the fact.
    #[serde(default)]
    pub follow_up_starts_fresh: bool,
}

/// What decides the actions beyond the task itself: the pair, the grant,
/// the conversation and the connection. All false by default (unknown is
/// treated as no blocker). `requester::actions` fills them in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one flag per row of the why_not table
pub struct ActionFacts {
    /// The pair with the task's device was removed.
    pub peer_unpaired: bool,
    /// The device's safety code changed and A hasn't re-checked it.
    pub peer_unverified: bool,
    /// The device's pinned encryption key can't be used (nothing can be
    /// sealed to it, `PeerView.key_invalid`).
    pub peer_key_unusable: bool,
    /// B revoked the grant.
    pub grant_revoked: bool,
    /// The grant expired (A's clock).
    pub grant_expired: bool,
    /// No grant from the device, or it doesn't share the task's agent.
    pub agent_not_shared: bool,
    /// The grant shares the agent, but no longer in the task's mode.
    pub mode_not_allowed: bool,
    /// A Mode 3 task whose pair this device does not hold as own-device,
    /// or whose agent's card does not say B does.
    pub mode3_needs_own_device: bool,
    /// A follow-up was sent in the conversation since this attempt.
    pub conversation_moved_on: bool,
    /// The resubmission chain holds the most attempts allowed (B's
    /// limit, task-lifecycle.md § On restart: 4, the first included).
    pub max_attempts: bool,
    /// Nothing is left of the time cap.
    pub wall_clock_used_up: bool,
    /// Nothing is left of the spend cap (Mode 2), by the figures A last
    /// noted for the chain's keys.
    pub spend_used_up: bool,
    /// B's connector may still re-run an interrupted task in the
    /// conversation by itself.
    pub b_may_resubmit: bool,
    /// Another task in the conversation hasn't ended.
    pub conversation_busy: bool,
    /// B's agent may still run an earlier turn in the conversation.
    pub runtime_may_continue: bool,
    /// A has no relay connection (files need it).
    pub offline: bool,
    /// The agent's card says another isolation or names another copy than
    /// when the conversation's newest task was sent
    /// ([`TaskActions::follow_up_starts_fresh`]).
    pub follow_up_starts_fresh: bool,
}

/// Whether `text` ends with a question mark (ASCII, full-width or Arabic),
/// past trailing blanks, closing quotes and brackets, and markdown emphasis.
#[must_use]
pub fn ends_with_question(text: &str) -> bool {
    text.trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '*' | '_' | '`' | '"' | '\'' | ')' | ']' | '\u{201d}' | '\u{2019}'
            )
    })
    .ends_with(['?', '\u{ff1f}', '\u{061f}'])
}

/// A's request to send a new task (the Send dialog).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendTaskRequest {
    pub agent_key: String,
    pub skill_id: Option<String>,
    pub mode: u8,
    pub caps: Caps,
    pub prompt: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// The local task this follows up (#174): the same agent, in that
    /// task's context, once it has ended.
    #[serde(default)]
    pub follow_up_of: Option<String>,
    /// The `since_ms` of the device's grant notice as the app showed it
    /// (or the time taken just before it fetched the notices; never the
    /// time it drew them), ms since the epoch. Once the task is queued,
    /// the grant notice of its device is dismissed if it hasn't changed
    /// since. Absent: the send dismisses nothing.
    #[serde(default)]
    pub notices_shown_ms: Option<u64>,
    /// Mode 3 only: what A chose within its approval, and A's
    /// confirmation to start on battery (ui-contract.md § 2.6.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3: Option<crate::mode3::view::Mode3Send>,
    /// Phase 2D (C53): the card this pass carries (`SendTask::card`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<batonly_core::a2a::CardPass>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use TaskState::{
        AuthRequired, Canceled, Completed, Failed, InputRequired, Rejected, Submitted, Working,
    };

    const ALL: [TaskState; 8] = [
        Submitted,
        AuthRequired,
        Working,
        InputRequired,
        Completed,
        Failed,
        Canceled,
        Rejected,
    ];

    #[test]
    fn terminal_states_have_no_exits() {
        for from in ALL.into_iter().filter(|s| s.is_terminal()) {
            for to in ALL {
                assert!(!from.can_move_to(to), "{from:?} -> {to:?} must be refused");
            }
        }
    }

    /// The allowed transitions are exactly the table in ui-contract.md §
    /// 2.5.2 (with the rows for the pending B-side changes, #449):
    /// every other pair of states is refused.
    #[test]
    fn transitions_are_the_contract_table() {
        let allowed = [
            (Submitted, AuthRequired),
            (Submitted, Working),
            // Start window, missing key, runtime not running.
            (Submitted, Failed),
            (Submitted, Canceled),
            // It starts waiting behind an earlier open task (#449).
            (Submitted, Submitted),
            (AuthRequired, Working),
            // B approved; the task waits behind an earlier open one (#449).
            (AuthRequired, Submitted),
            (AuthRequired, Rejected),
            // Mid-task approval declined or timed out.
            (AuthRequired, Failed),
            (AuthRequired, Canceled),
            (Working, InputRequired),
            (Working, AuthRequired),
            (Working, Working),
            (Working, Completed),
            (Working, Failed),
            (Working, Canceled),
            (InputRequired, Working),
            // INPUT_REQUIRED -> WORKING -> AUTH_REQUIRED (mid-task
            // approval), seen without the WORKING between (a snapshot,
            // a lost event).
            (InputRequired, AuthRequired),
            (InputRequired, Failed),
            (InputRequired, Canceled),
        ];
        for from in ALL {
            for to in ALL {
                assert_eq!(
                    from.can_move_to(to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn wire_names_match_a2a() {
        assert_eq!(
            serde_json::to_string(&InputRequired).unwrap(),
            "\"TASK_STATE_INPUT_REQUIRED\""
        );
        let s: TaskState = serde_json::from_str("\"TASK_STATE_AUTH_REQUIRED\"").unwrap();
        assert_eq!(s, AuthRequired);
    }

    #[test]
    fn display_status_follows_the_spec_table() {
        use DeliveryState as D;
        use DisplayStatus as S;
        let cases = [
            (D::Sending, None, None, S::Sending),
            (D::Queued, None, None, S::WaitingForB),
            (D::Delivered, None, None, S::Delivered),
            (D::Acked, None, None, S::Delivered),
            (D::Expired, None, None, S::NotDelivered),
            (D::Acked, Some(Submitted), None, S::QueuedAtB),
            (D::Acked, Some(AuthRequired), None, S::WaitingForApproval),
            (D::Acked, Some(Working), None, S::Working),
            (D::Acked, Some(InputRequired), None, S::NeedsAnswer),
            (D::Acked, Some(Completed), None, S::Done),
            (D::Acked, Some(Failed), Some("runtime_error"), S::Failed),
            (D::Acked, Some(Failed), Some("interrupted"), S::Interrupted),
            (
                D::Acked,
                Some(Canceled),
                Some("canceled_by_requester"),
                S::Canceled,
            ),
            (
                D::Acked,
                Some(Rejected),
                Some("approval_denied"),
                S::DeclinedByB,
            ),
        ];
        for (d, s, r, want) in cases {
            assert_eq!(
                DisplayStatus::from_parts(d, s, r),
                want,
                "{d:?} {s:?} {r:?}"
            );
        }
        assert_eq!(S::WaitingForB.label(), "Waiting for the other computer");
        assert_eq!(S::NeedsAnswer.label(), "Needs your answer");
    }

    #[test]
    fn a_task_b_ended_wants_attention_and_a_cancel_by_a_does_not() {
        use DisplayStatus as S;
        for r in [
            "canceled_by_provider",
            "grant_revoked",
            "sharing_paused",
            "peer_key_rotated",
            "peer_key_unusable",
            "mode3_not_own_device",
        ] {
            assert!(S::Canceled.wants_attention_for(Some(r)), "{r}");
        }
        // No task is canceled for an expired grant (grant.md).
        for r in [
            None,
            Some("canceled_by_requester"),
            Some("grant_expired"),
            Some("something_new"),
        ] {
            assert!(!S::Canceled.wants_attention_for(r), "{r:?}");
        }
        // `peer_unpaired` is A's or B's doing; the reason alone doesn't
        // say, so the app decides it with what it knows about the pair
        // (the desktop app's `notices.rs`).
        // The reason adds nothing to the other statuses.
        assert!(S::Done.wants_attention_for(None));
        assert!(S::NotAccepted.wants_attention_for(Some("grant_revoked")));
        assert!(!S::Working.wants_attention_for(Some("grant_revoked")));
        assert!(!S::Canceled.wants_attention());
    }

    /// `grant_outdated` (instances.md § 6.1): B refused a task queued
    /// under the agent's earlier sharing terms. *Not accepted*, notifies,
    /// can't be resubmitted, has no params; once the new grant and card
    /// are in, A can send it again (only knowingly: nothing resends it).
    /// Rows: the facts, then the `send_again` and `resubmit` states.
    #[test]
    fn grant_outdated_is_not_accepted_and_can_be_sent_again() {
        use WhyNot as W;
        let mut t = ended(Rejected, Some(reason::GRANT_OUTDATED));
        t.resubmittable = Some(false);
        t.task_id = Some("b".into());
        t.touch();
        assert_eq!(t.status, DisplayStatus::NotAccepted);
        assert!(t.wants_attention());
        assert!(t.reason_params.is_empty());
        assert!(reason::explain(reason::GRANT_OUTDATED).is_some());
        assert_eq!(
            reason::from_b(reason::GRANT_OUTDATED),
            Some("grant_outdated")
        );
        let rows: [(ActionFacts, ActionState, ActionState); 3] = [
            // The new grant and card arrived (B sends them first).
            (
                ActionFacts::default(),
                ActionState::ALLOWED,
                ActionState::first([(true, W::NotResubmittable)]),
            ),
            // Not yet, or the new grant no longer shares the agent.
            (
                ActionFacts {
                    agent_not_shared: true,
                    ..ActionFacts::default()
                },
                ActionState::first([(true, W::AgentNotShared)]),
                ActionState::first([(true, W::AgentNotShared)]),
            ),
            (
                ActionFacts {
                    grant_revoked: true,
                    ..ActionFacts::default()
                },
                ActionState::first([(true, W::GrantRevoked)]),
                ActionState::first([(true, W::GrantRevoked)]),
            ),
        ];
        for (i, (facts, send_again, resubmit)) in rows.iter().enumerate() {
            let a = t.actions_with(facts);
            assert_eq!(
                (a.send_again, a.resubmit),
                (*send_again, *resubmit),
                "row {i}"
            );
        }

        // At a flip to `shared`, a task that never started ends `FAILED
        // grant_outdated`, not resubmittable (instances.md § 6.1 step 3):
        // shown as failed, never resubmitted, sent again only knowingly.
        let mut t = ended(Failed, Some(reason::GRANT_OUTDATED));
        t.resubmittable = Some(false);
        t.task_id = Some("b".into());
        t.touch();
        assert_eq!(t.status, DisplayStatus::Failed);
        assert!(t.wants_attention());
        // A has words for it (#425), and its follow-up hint skips it
        // (`ran_in_copy`, requester/peers.rs `the_newest_task_b_ran_holds_the_terms`).
        assert!(reason::explain_for(reason::GRANT_OUTDATED, &t.reason_params).is_some());
        let a = t.actions_with(&ActionFacts::default());
        assert_eq!(
            (a.send_again, a.resubmit),
            (
                ActionState::ALLOWED,
                ActionState::first([(true, W::NotResubmittable)])
            )
        );
    }

    /// Every row of ui-contract.md § 2.5.3: each (delivery, state, reason)
    /// to its status, and whether a change into it notifies
    /// (`wants_attention_for`; `peer_unpaired` is the app's call).
    /// (delivery, state, reason, status, notifies)
    type Row<'a> = (
        DeliveryState,
        Option<TaskState>,
        Option<&'a str>,
        DisplayStatus,
        bool,
    );

    #[test]
    #[allow(clippy::too_many_lines)] // one table
    fn every_reason_maps_to_the_contract_s_status_and_notify_rule() {
        use DeliveryState as D;
        use DisplayStatus as S;
        let mut rows: Vec<Row<'_>> = vec![
            (D::Sending, None, None, S::Sending, false),
            (D::Queued, None, None, S::WaitingForB, false),
            (D::Delivered, None, None, S::Delivered, false),
            (D::Acked, None, None, S::Delivered, false),
            (D::Acked, None, Some("something_new"), S::Delivered, false),
            (D::Expired, None, Some("undelivered"), S::NotDelivered, true),
            // A-local: B's connector failed taking it.
            (D::Acked, None, Some("connector_fault"), S::Failed, true),
            (D::Delivered, None, Some("connector_fault"), S::Failed, true),
            (D::Acked, Some(Submitted), None, S::QueuedAtB, false),
            (
                D::Acked,
                Some(Submitted),
                Some("awaiting_provider_approval"),
                S::QueuedAtB,
                false,
            ),
            (
                D::Acked,
                Some(AuthRequired),
                Some("awaiting_provider_approval"),
                S::WaitingForApproval,
                false,
            ),
            (D::Acked, Some(Working), None, S::Working, false),
            (
                D::Acked,
                Some(InputRequired),
                Some("awaiting_requester_input"),
                S::NeedsAnswer,
                true,
            ),
            (D::Acked, Some(Completed), None, S::Done, true),
            (
                D::Acked,
                Some(Failed),
                Some("interrupted"),
                S::Interrupted,
                true,
            ),
            (
                D::Acked,
                Some(Failed),
                Some("sandbox_unavailable"),
                S::Interrupted,
                true,
            ),
            (
                D::Acked,
                Some(Rejected),
                Some("approval_denied"),
                S::DeclinedByB,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("canceled_by_requester"),
                S::Canceled,
                false,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("canceled_by_provider"),
                S::Canceled,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("grant_revoked"),
                S::Canceled,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("peer_key_rotated"),
                S::Canceled,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("sharing_paused"),
                S::Canceled,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("peer_key_unusable"),
                S::Canceled,
                true,
            ),
            (
                D::Acked,
                Some(Canceled),
                Some("peer_unpaired"),
                S::Canceled,
                false,
            ),
            // B withdrew its own-device mark for this computer: B ended
            // the running Mode 3 task.
            (
                D::Acked,
                Some(Canceled),
                Some("mode3_not_own_device"),
                S::Canceled,
                true,
            ),
            // No reason, or one A doesn't know: nothing says B did it.
            (D::Acked, Some(Canceled), None, S::Canceled, false),
            (
                D::Acked,
                Some(Canceled),
                Some("something_new"),
                S::Canceled,
                false,
            ),
        ];
        for r in ["cap_spend", "cap_wall_clock", "cap_turns", "key_limit"] {
            rows.push((D::Acked, Some(Failed), Some(r), S::StoppedAtLimit, true));
        }
        for r in [
            "runtime_error",
            "runtime_rate_limited",
            "runtime_response_too_large",
            "runtime_not_ready",
            "runtime_unavailable",
            "input_timeout",
            // A "send anyway" task waited too long behind an open earlier
            // task in its conversation (#449).
            "context_busy_timeout",
            "key_expired",
            "key_revoked",
            "upstream_budget",
            "credential_missing",
            "input_hidden_text",
            // Mid-task approval B didn't decide in time: FAILED.
            "approval_timeout",
            "something_new",
        ] {
            rows.push((D::Acked, Some(Failed), Some(r), S::Failed, true));
        }
        // Mid-task approval B declined: B said no, as before the start.
        rows.push((
            D::Acked,
            Some(Failed),
            Some("approval_denied"),
            S::DeclinedByB,
            true,
        ));
        rows.push((D::Acked, Some(Failed), None, S::Failed, true));
        for r in [
            "approval_timeout",
            "grant_revoked",
            "grant_expired",
            "grant_unknown",
            "caps_exceed_grant",
            "caps_missing",
            "credential_missing",
            "input_too_large",
            "input_hidden_text",
            "mode_not_allowed",
            // B's free tasks (starter-tasks.md § 8).
            "starter_used_up",
            "starter_unavailable",
            "mode3_mismatch",
            // B has not marked this computer as its user's own device.
            "mode3_not_own_device",
            "skill_denied",
            "plain_chat_denied",
            "skill_unknown",
            "agent_not_shared",
            "concurrency_limit",
            "not_resubmittable",
            "sharing_paused",
            "peer_unverified",
            // B couldn't seal to A's pinned key; A learns it on a later
            // reconciliation, once B can reach A again.
            "peer_key_unusable",
            // A-local: B's connector refused the request itself.
            "request_refused",
            "something_new",
        ] {
            rows.push((D::Acked, Some(Rejected), Some(r), S::NotAccepted, true));
        }
        rows.push((D::Acked, Some(Rejected), None, S::NotAccepted, true));
        for (d, st, r, want, notifies) in rows {
            let got = DisplayStatus::from_parts(d, st, r);
            assert_eq!(got, want, "{d:?} {st:?} {r:?}");
            assert_eq!(
                got.wants_attention_for(r),
                notifies,
                "{d:?} {st:?} {r:?} notify"
            );
        }
    }

    /// `reason_params.by` decides whether an unpairing or a key rotation
    /// notifies: B's doing does, A's own doesn't.
    #[test]
    fn who_unpaired_or_rotated_decides_whether_it_notifies() {
        let canceled = |reason: &str, by: Option<&str>| {
            let mut t = view();
            t.delivery = DeliveryState::Acked;
            t.state = Some(Canceled);
            let mut params = Map::new();
            if let Some(b) = by {
                params.insert("by".into(), b.into());
            }
            t.set_reason(Some(reason.into()), params);
            t.refresh_status();
            t.wants_attention()
        };
        assert!(canceled("peer_key_rotated", Some("peer")));
        assert!(canceled("peer_key_rotated", None), "A-local, before #386");
        assert!(!canceled("peer_key_rotated", Some("self")));
        assert!(canceled("peer_unpaired", Some("peer")));
        assert!(!canceled("peer_unpaired", Some("self")));
        assert!(!canceled("peer_unpaired", None), "the app decides");
        assert!(canceled("canceled_by_provider", Some("self")));
    }

    #[test]
    fn a_reason_from_b_is_a_code_and_never_an_a_only_one() {
        for ok in ["runtime_error", "something_new", "cap_turns", "a1_b"] {
            assert_eq!(reason::from_b(ok), Some(ok));
        }
        let long = "a".repeat(65);
        for refused in [
            "peer_key_rotated",
            "peer_unpaired",
            "connector_fault",
            "undelivered",
            "request_refused",
            "task_id_too_long",
            "Batonly says: update now",
            "Runtime_error",
            "_x",
            "",
            long.as_str(),
        ] {
            assert_eq!(reason::from_b(refused), None, "{refused:?}");
        }
        assert!(reason::is_code(&"a".repeat(64)));
    }

    /// #846: the two reply-check reasons are B's codes A takes as sent; a
    /// withheld reply is never resubmittable whatever B's wire says, an
    /// unavailable check follows the wire, and an unknown code-shaped
    /// reason (a later build's) still reads as a plain failure.
    #[test]
    fn reply_check_reasons_map_and_unknown_codes_stay_plain() {
        for code in [reason::REPLY_WITHHELD, reason::REPLY_CHECK_UNAVAILABLE] {
            assert!(reason::is_code(code));
            assert_eq!(reason::from_b(code), Some(code));
            assert!(reason::explain(code).is_some());
        }
        assert_eq!(reason::REPLY_WITHHELD, "reply_withheld");
        assert_eq!(reason::REPLY_CHECK_UNAVAILABLE, "reply_check_unavailable");
        for sent in [None, Some(true), Some(false)] {
            assert_eq!(
                reason::resubmittable_from_b(Some("reply_withheld"), sent),
                Some(false)
            );
        }
        assert_eq!(
            reason::resubmittable_from_b(Some("reply_check_unavailable"), Some(true)),
            Some(true)
        );
        assert_eq!(
            reason::resubmittable_from_b(Some("reply_check_unavailable"), None),
            None
        );
        assert_eq!(reason::resubmittable_from_b(None, Some(true)), Some(true));
        // A code A does not know: kept as a code, no words of its own (the
        // front end reads it as a plain failure).
        assert_eq!(reason::from_b("reply_new_thing"), Some("reply_new_thing"));
        assert!(reason::explain("reply_new_thing").is_none());
        assert_eq!(
            reason::resubmittable_from_b(Some("reply_new_thing"), Some(true)),
            Some(true)
        );
        // Not code-shaped: no reason at all.
        assert_eq!(reason::from_b("Reply withheld: because"), None);
    }

    /// #399: `code` is read first, then the mirrored `reason`; an unknown
    /// code-shaped value is kept (a plain failure to the front end), one
    /// that is not code-shaped, or A-only, is no reason.
    #[test]
    fn code_is_read_before_reason() {
        assert_eq!(reason::from_b_fields(Some("busy"), Some("x")), Some("busy"));
        assert_eq!(reason::from_b_fields(None, Some("lapsed")), Some("lapsed"));
        assert_eq!(reason::from_b_fields(Some("lapsed"), None), Some("lapsed"));
        assert_eq!(reason::from_b_fields(None, None), None);
        assert_eq!(
            reason::from_b_fields(Some("a_future_code"), None),
            Some("a_future_code")
        );
        // A present `code` that is not a code is not replaced by `reason`.
        assert_eq!(
            reason::from_b_fields(Some("No code."), Some("lapsed")),
            None
        );
        assert_eq!(
            reason::from_b_fields(Some("undelivered"), Some("lapsed")),
            None
        );
        assert_eq!(
            reason::from_b_fields(Some("plain_chat_denied"), None),
            Some(reason::PLAIN_CHAT_NOT_ALLOWED)
        );
    }

    /// errors.md § Task reasons lists exactly the reasons B's connector
    /// can set (`batonly_core::protocol::TaskReason`) and the ones A's app
    /// knows beside them: those only A sets ([`reason::A_ONLY`]), A's own
    /// `plain_chat_not_allowed`, and `grant_outdated` (decided, A reads it;
    /// B does not send it yet).
    #[test]
    fn the_documented_task_reasons_are_the_ones_known() {
        const DOC: &str = include_str!("../../../docs/protocol/errors.md");
        let section = DOC
            .split("\n## Task reasons\n")
            .nth(1)
            .expect("errors.md has the task reasons section");
        let section = section.split("\n## ").next().unwrap_or(section);
        let mut documented: Vec<&str> = section
            .lines()
            .filter_map(|l| l.strip_prefix("| `"))
            .filter_map(|l| l.split_once("` |").map(|(code, _)| code))
            .collect();
        documented.sort_unstable();
        let mut known: Vec<&str> = batonly_core::protocol::TaskReason::ALL
            .iter()
            .map(|r| r.as_str())
            .chain(reason::A_ONLY)
            .chain([reason::PLAIN_CHAT_NOT_ALLOWED, reason::GRANT_OUTDATED])
            .collect();
        known.sort_unstable();
        known.dedup();
        assert_eq!(documented, known);
    }

    /// The codes B's command results carry (errors.md § B command results
    /// and errors) and A's list of them are the same set, and A takes each
    /// as sent. A code added to one and not the other fails here.
    #[test]
    fn the_documented_command_codes_are_the_ones_a_knows() {
        const DOC: &str = include_str!("../../../docs/protocol/errors.md");
        let section = DOC
            .split("\n## B command results and errors (B only)")
            .nth(1)
            .expect("errors.md has the B command results section");
        let section = section.split("\n## ").next().unwrap_or(section);
        let documented: Vec<&str> = section
            .lines()
            .filter_map(|l| l.strip_prefix("| `"))
            .filter_map(|l| l.split_once("` |").map(|(code, _)| code))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for code in &documented {
            assert!(seen.insert(*code), "{code} is documented twice");
            assert!(
                reason::B_COMMAND_CODES.contains(code),
                "{code} is in errors.md but not in B_COMMAND_CODES"
            );
        }
        for code in reason::B_COMMAND_CODES {
            assert!(
                seen.contains(code),
                "{code} is in B_COMMAND_CODES but not in errors.md"
            );
            assert!(reason::is_code(code), "{code}");
            assert_eq!(reason::from_b(code), Some(code), "{code}");
            assert!(!reason::A_ONLY.contains(&code), "{code}");
        }
        assert_eq!(documented.len(), reason::B_COMMAND_CODES.len());
    }

    /// #444: B's own refusal of a task with no skill, and A's own code for
    /// the same, read the same plain words.
    #[test]
    fn plain_chat_denied_has_plain_wording() {
        let text = "The other computer doesn't take plain questions for this agent. Choose a skill and send again.";
        assert_eq!(reason::explain("plain_chat_denied"), Some(text));
        assert_eq!(reason::explain("plain_chat_not_allowed"), Some(text));
        // B's code is shown as A's own.
        assert_eq!(
            reason::from_b("plain_chat_denied"),
            Some("plain_chat_not_allowed")
        );
        assert_eq!(
            reason::from_b("plain_chat_not_allowed"),
            Some("plain_chat_not_allowed")
        );
    }

    #[test]
    fn status_codes_are_stable_and_declined_is_retired() {
        use DisplayStatus as S;
        for (s, code) in [
            (S::StoppedAtLimit, "stopped_at_limit"),
            (S::DeclinedByB, "declined_by_b"),
            (S::NotAccepted, "not_accepted"),
            (S::WaitingForB, "waiting_for_b"),
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), code);
        }
        // A view stored before #386 still reads; it is never written so.
        let old: S = serde_json::from_str("\"declined\"").unwrap();
        assert_ne!(serde_json::to_value(old).unwrap(), "declined");
        // Labels never hold a name the other device sent: "the other computer" (C80).
        assert_eq!(S::StoppedAtLimit.label(), "Stopped at your limit");
        assert_eq!(S::DeclinedByB.label(), "Declined by the other computer");
        assert_eq!(S::NotAccepted.label(), "Not accepted");
    }

    fn view() -> TaskView {
        let mut t: TaskView = serde_json::from_value(serde_json::json!({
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
        t.refresh_status();
        t
    }

    /// M2-05: `provider_figure` is a decimal string beside `usage`, left
    /// out of the JSON while there is none; a view saved before the field
    /// (as [`view`] is) loads without it, and one with it keeps it.
    #[test]
    fn the_provider_figure_is_a_decimal_string_and_optional() {
        let old = view();
        assert_eq!(old.provider_figure, None);
        let v = serde_json::to_value(&old).unwrap();
        assert!(v.get("provider_figure").is_none(), "{v}");

        let mut t = view();
        t.mode = 2;
        t.provider_figure = Some("1.25".into());
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["provider_figure"], serde_json::json!("1.25"));
        let back: TaskView = serde_json::from_value(v).unwrap();
        assert_eq!(back.provider_figure.as_deref(), Some("1.25"));
        assert_eq!(back, t);
    }

    fn ended(state: TaskState, reason: Option<&str>) -> TaskView {
        let mut t = view();
        t.delivery = DeliveryState::Acked;
        t.task_id = Some("b1".into());
        t.state = Some(state);
        t.reason = reason.map(str::to_owned);
        t.refresh_status();
        t
    }

    #[test]
    fn a_view_without_reason_params_or_actions_reads_with_them_empty() {
        let t = view();
        assert!(t.reason_params.is_empty());
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["reason_params"], serde_json::json!({}));
        assert_eq!(
            v["actions"]["cancel"],
            serde_json::json!({"allowed": true, "why_not": null})
        );
        assert_eq!(
            v["actions"]["answer"],
            serde_json::json!({"allowed": false, "why_not": "not_waiting"})
        );
    }

    #[test]
    fn cap_reasons_record_the_effective_limit() {
        let mut t = view();
        t.caps = Caps {
            spend_usd: Some("2.00".parse().unwrap()),
            wall_clock_s: Some(7200),
            turns: Some(50),
        };
        // B lowered the time cap: the effective one is what was hit.
        t.b_caps = Some(Caps {
            wall_clock_s: Some(3600),
            ..Caps::default()
        });
        let p = |t: &TaskView, r: &str| serde_json::Value::Object(t.cap_reason_params(Some(r)));
        assert_eq!(p(&t, "cap_spend"), serde_json::json!({"limit": "2.00"}));
        assert_eq!(p(&t, "key_limit"), serde_json::json!({"limit": "2.00"}));
        assert_eq!(p(&t, "cap_wall_clock"), serde_json::json!({"limit": 3600}));
        assert_eq!(p(&t, "cap_turns"), serde_json::json!({"limit": 50}));
        assert_eq!(p(&t, "runtime_error"), serde_json::json!({}));
        t.caps = Caps::default();
        assert_eq!(p(&t, "cap_turns"), serde_json::json!({}));
    }

    #[test]
    fn a_new_reason_replaces_the_old_one_s_params() {
        let mut t = view();
        let mut params = Map::new();
        params.insert("limit".into(), 3.into());
        t.set_reason(Some("cap_turns".into()), params.clone());
        // The same reason again keeps what was recorded.
        t.set_reason(Some("cap_turns".into()), Map::new());
        assert_eq!(t.reason_params, params);
        t.set_reason(Some("runtime_error".into()), Map::new());
        assert!(t.reason_params.is_empty());
    }

    #[test]
    fn task_local_actions() {
        use WhyNot as W;
        let a = |t: &TaskView| t.actions;
        // Sending: cancel only.
        let t = view();
        assert_eq!(a(&t).cancel, ActionState::ALLOWED);
        assert_eq!(a(&t).answer.why_not, Some(W::NotWaiting));
        assert_eq!(a(&t).resubmit.why_not, Some(W::NotResubmittable));
        assert_eq!(a(&t).send_again.why_not, Some(W::NotEnded));
        assert_eq!(a(&t).follow_up.why_not, Some(W::NotEnded));
        assert_eq!(a(&t).reveal_results.why_not, Some(W::NoResults));
        // Waiting for A.
        let t = ended(InputRequired, Some("awaiting_requester_input"));
        assert_eq!(a(&t).answer, ActionState::ALLOWED);
        assert_eq!(a(&t).cancel, ActionState::ALLOWED);
        // Done, saved.
        let mut t = ended(Completed, None);
        t.results_dir = Some("/r".into());
        t.refresh_status();
        assert_eq!(a(&t).cancel.why_not, Some(W::AlreadyEnded));
        assert_eq!(a(&t).send_again.why_not, Some(W::HasResult));
        assert_eq!(a(&t).follow_up, ActionState::ALLOWED);
        assert_eq!(a(&t).reveal_results, ActionState::ALLOWED);
        // Interrupted, resubmittable: re-run it rather than follow up.
        let mut t = ended(Failed, Some("interrupted"));
        t.resubmittable = Some(true);
        t.refresh_status();
        assert_eq!(a(&t).resubmit, ActionState::ALLOWED);
        assert_eq!(a(&t).send_again, ActionState::ALLOWED);
        assert_eq!(a(&t).follow_up.why_not, Some(W::CanResubmit));
        t.resubmitted = true;
        t.refresh_status();
        assert_eq!(a(&t).resubmit.why_not, Some(W::AlreadyResubmitted));
        assert_eq!(a(&t).send_again.why_not, Some(W::AlreadyResubmitted));
        // A mode the grant dropped comes right after the agent rows; a
        // follow-up may pick another mode.
        let dropped = ActionFacts {
            mode_not_allowed: true,
            ..ActionFacts::default()
        };
        let d = t.actions_with(&dropped);
        assert_eq!(d.resubmit.why_not, Some(W::ModeNotAllowed));
        assert_eq!(d.send_again.why_not, Some(W::ModeNotAllowed));
        assert_ne!(d.follow_up.why_not, Some(W::ModeNotAllowed));
        assert_eq!(a(&t).follow_up.why_not, Some(W::AlreadyResubmitted));
        // connector_fault: ended (no cancel), resubmittable, no conversation
        // on B to follow up.
        let mut t = view();
        t.delivery = DeliveryState::Acked;
        t.reason = Some("connector_fault".into());
        t.resubmittable = Some(true);
        t.refresh_status();
        assert_eq!(t.status, DisplayStatus::Failed);
        assert_eq!(a(&t).cancel.why_not, Some(W::AlreadyEnded));
        assert_eq!(a(&t).resubmit, ActionState::ALLOWED);
        assert_eq!(a(&t).send_again, ActionState::ALLOWED);
        // Ended, but there is no conversation on B: re-run it.
        assert_eq!(a(&t).follow_up.why_not, Some(W::CanResubmit));
        t.resubmittable = Some(false);
        t.refresh_status();
        assert_eq!(a(&t).follow_up.why_not, Some(W::NoConversation));
        // Not delivered: send again, nothing else.
        let mut t = view();
        t.delivery = DeliveryState::Expired;
        t.reason = Some("undelivered".into());
        t.refresh_status();
        assert_eq!(a(&t).cancel.why_not, Some(W::AlreadyEnded));
        assert_eq!(a(&t).send_again, ActionState::ALLOWED);
        assert_eq!(a(&t).resubmit.why_not, Some(W::NotResubmittable));
        assert_eq!(a(&t).follow_up.why_not, Some(W::NoConversation));
    }

    /// The first row of the § 2.5.8 table that applies wins, per action.
    #[test]
    #[allow(clippy::too_many_lines)] // one walk per action through the table
    fn why_not_takes_the_first_row_in_table_order() {
        use WhyNot as W;
        let mut t = ended(Failed, Some("interrupted"));
        t.resubmittable = Some(true);
        t.attachments.push(Attachment {
            path: "/f".into(),
            name: "f".into(),
            size: 1,
            sha256: None,
        });
        let all = ActionFacts {
            peer_unpaired: true,
            peer_unverified: true,
            peer_key_unusable: true,
            grant_revoked: true,
            grant_expired: true,
            agent_not_shared: true,
            mode_not_allowed: true,
            mode3_needs_own_device: true,
            conversation_moved_on: true,
            max_attempts: true,
            wall_clock_used_up: true,
            spend_used_up: true,
            b_may_resubmit: true,
            conversation_busy: true,
            runtime_may_continue: true,
            offline: true,
            follow_up_starts_fresh: true,
        };
        // Peel the facts off one by one, in table order: each step shows
        // the next row.
        let resubmit = [
            W::PeerUnpaired,
            W::PeerUnverified,
            W::PeerKeyUnusable,
            W::GrantRevoked,
            W::GrantExpired,
            W::AgentNotShared,
            W::Mode3NeedsOwnDevice,
            W::ModeNotAllowed,
            W::ConversationMovedOn,
            W::MaxAttempts,
            W::WallClockUsedUp,
            W::SpendUsedUp,
            W::OfflineWithFiles,
        ];
        let mut f = all;
        for want in resubmit {
            assert_eq!(t.actions_with(&f).resubmit.why_not, Some(want));
            clear(&mut f, want);
        }
        assert_eq!(t.actions_with(&f).resubmit, ActionState::ALLOWED);

        // follow_up on an ended task that can't be re-run.
        t.resubmittable = Some(false);
        let follow_up = [
            W::PeerUnpaired,
            W::PeerUnverified,
            W::PeerKeyUnusable,
            W::GrantRevoked,
            W::GrantExpired,
            W::AgentNotShared,
            W::BMayResubmit,
            W::ConversationBusy,
            W::RuntimeMayContinue,
        ];
        let mut f = all;
        for want in follow_up {
            assert_eq!(t.actions_with(&f).follow_up.why_not, Some(want));
            clear(&mut f, want);
        }
        assert_eq!(t.actions_with(&f).follow_up, ActionState::ALLOWED);
        // A re-runnable attempt beats what B may do in the conversation.
        t.resubmittable = Some(true);
        let f = ActionFacts {
            b_may_resubmit: true,
            conversation_busy: true,
            ..ActionFacts::default()
        };
        assert_eq!(t.actions_with(&f).follow_up.why_not, Some(W::CanResubmit));

        // send_again: the pair beats the files; not one with a result.
        let mut f = all;
        for want in [
            W::PeerUnpaired,
            W::PeerUnverified,
            W::PeerKeyUnusable,
            W::GrantRevoked,
            W::GrantExpired,
            W::AgentNotShared,
            W::Mode3NeedsOwnDevice,
            W::ModeNotAllowed,
            W::OfflineWithFiles,
        ] {
            assert_eq!(t.actions_with(&f).send_again.why_not, Some(want));
            clear(&mut f, want);
        }
        assert_eq!(t.actions_with(&f).send_again, ActionState::ALLOWED);
        let done = ended(Completed, None);
        assert_eq!(
            done.actions_with(&all).send_again.why_not,
            Some(W::PeerUnpaired)
        );
        let pair_ok = ActionFacts {
            offline: true,
            ..ActionFacts::default()
        };
        assert_eq!(
            done.actions_with(&pair_ok).send_again.why_not,
            Some(W::HasResult)
        );
        // (Answer and cancel: the next test.)
        // Offline without files blocks nothing.
        let mut no_files = ended(Failed, Some("interrupted"));
        no_files.resubmittable = Some(true);
        assert!(no_files.actions_with(&pair_ok).resubmit.allowed);
    }

    /// An answer and a cancel are sent to the task's device too: a key
    /// that can't be used blocks them, before their own rows (table
    /// order), and nothing else about the pair or the grant does.
    #[test]
    fn a_key_that_cant_be_used_blocks_answer_and_cancel() {
        use WhyNot as W;
        let key = ActionFacts {
            peer_key_unusable: true,
            ..ActionFacts::default()
        };
        let waiting = ended(InputRequired, None);
        let a = waiting.actions_with(&key);
        assert_eq!(a.answer.why_not, Some(W::PeerKeyUnusable));
        assert_eq!(a.cancel.why_not, Some(W::PeerKeyUnusable));
        let a = waiting.actions_with(&ActionFacts::default());
        assert!(a.answer.allowed && a.cancel.allowed);
        // Before the task's own rows.
        let over = ended(Failed, Some("interrupted"));
        let a = over.actions_with(&key);
        assert_eq!(a.answer.why_not, Some(W::PeerKeyUnusable));
        assert_eq!(a.cancel.why_not, Some(W::PeerKeyUnusable));
        let a = over.actions_with(&ActionFacts::default());
        assert_eq!(a.answer.why_not, Some(W::NotWaiting));
        assert_eq!(a.cancel.why_not, Some(W::AlreadyEnded));
        // No other fact blocks them.
        let rest = ActionFacts {
            peer_key_unusable: false,
            peer_unpaired: true,
            peer_unverified: true,
            grant_revoked: true,
            grant_expired: true,
            agent_not_shared: true,
            mode_not_allowed: true,
            mode3_needs_own_device: true,
            conversation_moved_on: true,
            max_attempts: true,
            wall_clock_used_up: true,
            spend_used_up: true,
            b_may_resubmit: true,
            conversation_busy: true,
            runtime_may_continue: true,
            offline: true,
            follow_up_starts_fresh: true,
        };
        let a = waiting.actions_with(&rest);
        assert!(a.answer.allowed && a.cancel.allowed);
    }

    /// A follow-up waits for a re-run that only the connection holds up:
    /// sending it would turn `offline_with_files` into
    /// `conversation_moved_on` for good.
    #[test]
    fn a_follow_up_waits_for_a_re_run_held_up_only_by_the_connection() {
        use WhyNot as W;
        let file = Attachment {
            path: "/f".into(),
            name: "f".into(),
            size: 1,
            sha256: None,
        };
        // (files, offline, other blocker) -> (resubmit, follow_up)
        let rows = [
            (
                true,
                true,
                false,
                Some(W::OfflineWithFiles),
                Some(W::CanResubmit),
            ),
            (true, false, false, None, Some(W::CanResubmit)),
            (false, true, false, None, Some(W::CanResubmit)),
            // A lasting blocker: the follow-up is the way on.
            (true, true, true, Some(W::MaxAttempts), None),
            (false, false, true, Some(W::MaxAttempts), None),
        ];
        for (files, offline, lasting, resubmit, follow_up) in rows {
            let mut t = ended(Failed, Some("interrupted"));
            t.resubmittable = Some(true);
            if files {
                t.attachments.push(file.clone());
            }
            let f = ActionFacts {
                offline,
                max_attempts: lasting,
                ..ActionFacts::default()
            };
            let a = t.actions_with(&f);
            let case = format!("files {files}, offline {offline}, lasting {lasting}");
            assert_eq!(a.resubmit.why_not, resubmit, "{case}");
            assert_eq!(a.follow_up.why_not, follow_up, "{case}");
        }
    }

    /// `may_continue_until`: `updated_at` + 10 min while B's agent may
    /// still run the lost turn; derived on every refresh.
    #[test]
    fn may_continue_until_is_ten_minutes_after_the_last_change() {
        let rows = [
            (
                Some(true),
                "2026-11-18T00:00:00Z",
                Some("2026-11-18T00:10:00Z"),
            ),
            (
                Some(true),
                "2026-11-18T23:55:30Z",
                Some("2026-11-19T00:05:30Z"),
            ),
            (Some(false), "2026-11-18T00:00:00Z", None),
            (None, "2026-11-18T00:00:00Z", None),
            (Some(true), "not a time", None),
        ];
        for (may, updated, want) in rows {
            let mut t = ended(Failed, Some("interrupted"));
            t.runtime_may_continue = may;
            t.updated_at = updated.into();
            t.refresh_status();
            assert_eq!(t.may_continue_until.as_deref(), want, "{may:?} {updated}");
        }
        // The fact's rule: only an end the turn could outlive.
        for (state, reason, set) in [
            (Failed, "interrupted", true),
            (Canceled, "canceled_by_requester", true),
            (Canceled, "canceled_by_provider", true),
            (Canceled, "sharing_paused", true),
            (Failed, "cap_spend", false),
            (Failed, "key_limit", false),
            (Canceled, "grant_revoked", false),
            (Completed, "interrupted", false),
            (Working, "interrupted", false),
        ] {
            let mut t = ended(state, Some(reason));
            t.runtime_may_continue = Some(true);
            t.refresh_status();
            assert_eq!(t.may_continue_until.is_some(), set, "{state:?} {reason}");
            assert_eq!(t.may_still_run_turn(), set);
        }
    }

    /// A's own `mode3_needs_own_device` (mode3.md § 14.2): B can't make A
    /// say it, a Mode 3 task A ended before sending it is over and can't
    /// be canceled, and the words name the device that hasn't marked the
    /// pair. B's `mode3_not_own_device` is taken from B and explained.
    #[test]
    fn mode3_own_device_reasons_are_a_local_or_bs_and_explained() {
        let code = reason::MODE3_NEEDS_OWN_DEVICE;
        assert_eq!(code, "mode3_needs_own_device");
        assert!(reason::A_ONLY.contains(&code));
        assert_eq!(reason::from_b(code), None);
        let from_b = reason::MODE3_NOT_OWN_DEVICE;
        assert_eq!(from_b, "mode3_not_own_device");
        assert_eq!(reason::from_b(from_b), Some(from_b));
        assert!(reason::explain(from_b).unwrap().contains("own devices"));

        // Never sent: no state, and over whatever the relay confirmed.
        for d in [
            DeliveryState::Sending,
            DeliveryState::Queued,
            DeliveryState::Delivered,
        ] {
            let status = DisplayStatus::from_parts(d, None, Some(code));
            assert_eq!(status, DisplayStatus::NotDelivered, "{d:?}");
            assert!(status.is_final());
        }
        let mut t = ended(TaskState::Canceled, Some(code));
        t.state = None;
        t.delivery = DeliveryState::Sending;
        t.refresh_status();
        assert!(t.has_ended() && !t.can_cancel());
        // The inbox shows it; it is never a notification.
        assert!(!t.wants_attention());
        // An open one A canceled for it: `CANCELED`, A's own outcome.
        let canceled = ended(TaskState::Canceled, Some(code));
        assert_eq!(canceled.status, DisplayStatus::Canceled);
        assert!(!canceled.wants_attention());

        let words = |missing: Option<&str>| {
            let mut p = Map::new();
            if let Some(m) = missing {
                p.insert("missing".into(), Value::from(m));
            }
            reason::explain_for(code, &p).unwrap()
        };
        assert!(words(Some("this_device")).contains("this computer hasn't marked"));
        assert!(words(Some("other_device")).contains("the other computer hasn't marked"));
        assert!(words(Some("both")).contains("neither computer"));
        for missing in [None, Some("something_new")] {
            assert!(words(missing).contains("own devices"), "{missing:?}");
        }
    }

    /// The offer's own-device state: Mode 3 only when both devices hold
    /// the pair, else the local `mode3_needs_own_device` and which is
    /// missing.
    #[test]
    fn mode3_own_device_says_which_device_is_missing() {
        let rows = [
            (true, true, None),
            (false, true, Some("this_device")),
            (true, false, Some("other_device")),
            (false, false, Some("both")),
        ];
        for (this_device, other_device, missing) in rows {
            let m = Mode3OwnDevice {
                this_device,
                other_device,
            };
            assert_eq!(m.both(), missing.is_none());
            assert_eq!(m.missing(), missing);
            assert_eq!(
                m.why_not(),
                missing.map(|_| WhyNot::Mode3NeedsOwnDevice),
                "{m:?}"
            );
            assert_eq!(
                m.params().get("missing").and_then(Value::as_str),
                missing,
                "{m:?}"
            );
        }
        assert_eq!(
            serde_json::to_value(WhyNot::Mode3NeedsOwnDevice).unwrap(),
            "mode3_needs_own_device"
        );
    }

    fn clear(f: &mut ActionFacts, w: WhyNot) {
        use WhyNot as W;
        match w {
            W::PeerUnpaired => f.peer_unpaired = false,
            W::PeerUnverified => f.peer_unverified = false,
            W::PeerKeyUnusable => f.peer_key_unusable = false,
            W::GrantRevoked => f.grant_revoked = false,
            W::GrantExpired => f.grant_expired = false,
            W::AgentNotShared => f.agent_not_shared = false,
            W::ModeNotAllowed => f.mode_not_allowed = false,
            W::Mode3NeedsOwnDevice => f.mode3_needs_own_device = false,
            W::ConversationMovedOn => f.conversation_moved_on = false,
            W::MaxAttempts => f.max_attempts = false,
            W::WallClockUsedUp => f.wall_clock_used_up = false,
            W::SpendUsedUp => f.spend_used_up = false,
            W::BMayResubmit => f.b_may_resubmit = false,
            W::ConversationBusy => f.conversation_busy = false,
            W::RuntimeMayContinue => f.runtime_may_continue = false,
            W::OfflineWithFiles => f.offline = false,
            _ => unreachable!("{w:?} is not a fact"),
        }
    }

    #[test]
    fn questions_are_found_at_the_end_only() {
        for t in [
            "Which year?",
            "Which year?  \n",
            "**Which year?**",
            "Shall I go on?\u{201d}",
            "(Which year?)",
            "\u{3069}\u{3061}\u{3089}\u{ff1f}",
        ] {
            assert!(ends_with_question(t), "{t:?}");
        }
        for t in [
            "Which year? Tell me.",
            "Done.",
            "",
            "?!",
            "Which year? (2024 or 2025)",
        ] {
            assert!(!ends_with_question(t), "{t:?}");
        }
    }

    #[test]
    fn who_unpaired_or_rotated_picks_the_sentence() {
        let by = |b: &str| {
            let mut m = Map::new();
            m.insert("by".into(), b.into());
            m
        };
        let none = Map::new();
        let s = |c: &str, p: &Map<String, Value>| reason::explain_for(c, p).unwrap();
        assert!(s("peer_unpaired", &by("self")).starts_with("You unpaired"));
        assert!(s("peer_unpaired", &by("peer")).starts_with("The other computer unpaired"));
        assert_eq!(
            s("peer_unpaired", &none),
            reason::explain("peer_unpaired").unwrap()
        );
        assert!(s("peer_key_rotated", &by("self")).starts_with("This computer moved"));
        assert!(!s("peer_key_rotated", &by("self")).contains("safety code"));
        assert!(s("peer_key_rotated", &by("peer")).contains("safety code changed"));
        assert!(s("peer_key_rotated", &none).contains("safety code changed"));
        assert_eq!(
            s("runtime_error", &by("self")),
            reason::explain("runtime_error").unwrap()
        );
        assert!(s("peer_key_unusable", &none).contains("send it again"));
        assert!(reason::from_b("peer_key_unusable").is_some());
        assert!(reason::explain_for("something_new", &none).is_none());
    }

    /// starter-tasks.md § 8: the free-task reasons are B's, so A takes
    /// them as B sends them (never an A-only code), with words for each
    /// of the four reasons a free task can end in: B's `REJECTED` ones
    /// (`starter_used_up`, `starter_unavailable`, `mode_not_allowed` when
    /// the grant has no `starter`) and `cap_spend`. The words say nothing
    /// of "starter", "Mode 1" or an allowance (ui-contract.md § 2.5).
    #[test]
    fn the_free_task_reasons_are_b_reasons_with_plain_words() {
        use batonly_core::protocol::TaskReason;
        for r in [
            TaskReason::StarterUsedUp,
            TaskReason::StarterUnavailable,
            TaskReason::ModeNotAllowed,
            TaskReason::CapSpend,
        ] {
            let code = r.as_str();
            assert_eq!(reason::from_b(code), Some(code), "{code}");
            assert!(!reason::A_ONLY.contains(&code), "{code}");
            let words = reason::explain_for(code, &Map::new()).unwrap();
            for banned in ["starter", "Mode 1", "allowance"] {
                assert!(
                    !words.to_lowercase().contains(&banned.to_lowercase()),
                    "{code}: {words}"
                );
            }
        }
        // Both end the task as REJECTED, shown "Not accepted", and
        // neither is resubmittable: B's refusal is final.
        for code in ["starter_used_up", "starter_unavailable"] {
            let status = DisplayStatus::from_parts(
                DeliveryState::Acked,
                Some(TaskState::Rejected),
                Some(code),
            );
            assert_eq!(status, DisplayStatus::NotAccepted, "{code}");
        }
    }

    /// The actions of a newer task version win over a later computation
    /// from an older one (a reply that read version N+1 after the worker
    /// took its rev for N+2).
    #[test]
    fn actions_of_a_newer_version_win_over_a_later_rev() {
        let mut reply = view();
        reply.version = 5;
        reply.actions_version = 5;
        reply.actions_rev = 20;
        let mut event = view();
        event.version = 6;
        event.actions_version = 6;
        event.actions_rev = 10;
        assert!(event.actions_key() > reply.actions_key());
        let mut later = event.clone();
        later.actions_rev = 11;
        assert!(later.actions_key() > event.actions_key());
        // Task-local actions are of the view's own version.
        let t = view();
        assert_eq!(t.actions_version, t.version);
    }

    #[test]
    fn unknown_reasons_have_no_explanation() {
        assert!(reason::explain("interrupted").is_some());
        assert!(reason::explain("something_new").is_none());
    }

    /// A-local `send_abandoned`: A's outbox gave up a Mode 3 request that
    /// may have reached B. Never taken from B; the task is `canceled`, it
    /// notifies (the user did not cancel it), and its words follow
    /// `cause`, never "You canceled this task.".
    #[test]
    fn send_abandoned_is_a_local_notifies_and_is_worded_by_cause() {
        let code = reason::SEND_ABANDONED;
        assert_eq!(code, "send_abandoned");
        assert!(reason::A_ONLY.contains(&code));
        assert_eq!(reason::from_b(code), None);
        let mut t = view();
        t.state = Some(TaskState::Canceled);
        t.reason = Some(code.into());
        t.refresh_status();
        assert_eq!(t.status, DisplayStatus::Canceled);
        assert!(DisplayStatus::Canceled.wants_attention_for(Some(code)));
        assert!(t.wants_attention());
        assert!(!t.can_cancel());
        let cause = |c: &str| {
            let mut m = Map::new();
            m.insert("cause".into(), Value::from(c));
            m
        };
        assert_eq!(
            reason::explain_for(code, &cause("waited")),
            Some(
                "This couldn't be sent in time. The other computer may have received it, so it was canceled there. Send it again as a new task."
            )
        );
        assert_eq!(
            reason::explain_for(code, &cause("refused")),
            Some(
                "The other computer kept refusing messages from this computer. The request may have arrived earlier, so it was canceled. Send it again later."
            )
        );
        assert_eq!(
            reason::explain_for(code, &Map::new()),
            reason::explain_for(code, &cause("waited"))
        );
        assert_eq!(
            reason::explain(code),
            reason::explain_for(code, &cause("waited"))
        );
        for c in ["waited", "refused"] {
            assert_ne!(
                reason::explain_for(code, &cause(c)),
                reason::explain(reason::CANCELED_BY_REQUESTER)
            );
        }
    }

    /// B's `peer_unverified`: a code A takes from B. A task B did not
    /// take for it is `not_accepted` (it notifies), one B ended for it is
    /// `canceled`; both get the sentence that sends A to compare the
    /// safety words again.
    #[test]
    fn peer_unverified_from_b_is_explained_as_a_re_verification() {
        let code = reason::PEER_UNVERIFIED;
        assert_eq!(code, "peer_unverified");
        assert_eq!(reason::from_b(code), Some(code));
        assert!(!reason::A_ONLY.contains(&code));
        let rejected = ended(Rejected, Some(code));
        assert_eq!(rejected.status, DisplayStatus::NotAccepted);
        assert!(rejected.wants_attention());
        let canceled = ended(Canceled, Some(code));
        assert_eq!(canceled.status, DisplayStatus::Canceled);
        let text = "The other computer's safety code changed; compare the safety words with them again (see Devices), then send again.";
        assert_eq!(reason::explain(code), Some(text));
        assert_eq!(reason::explain_for(code, &Map::new()), Some(text));
    }

    /// B's `context_busy_timeout` (#449): a code A takes from B, shown as
    /// `failed` (it notifies), with its own sentence; resubmittable, so
    /// the task can be re-run.
    #[test]
    fn context_busy_timeout_is_a_failure_a_can_send_again() {
        let code = "context_busy_timeout";
        assert_eq!(reason::from_b(code), Some(code));
        let mut t = ended(Failed, Some(code));
        t.resubmittable = Some(true);
        t.refresh_status();
        assert_eq!(t.status, DisplayStatus::Failed);
        assert!(t.wants_attention());
        assert!(t.actions.resubmit.allowed);
        assert_eq!(
            reason::explain_for(code, &Map::new()),
            Some(
                "The other computer's agent was busy with your earlier task in this conversation for too long. Send it again."
            )
        );
        // While the conversation is still busy, a re-run would only wait
        // and time out again; a follow-up still waits for the re-run.
        let busy = ActionFacts {
            conversation_busy: true,
            ..ActionFacts::default()
        };
        let a = t.actions_with(&busy);
        assert_eq!(a.resubmit.why_not, Some(WhyNot::ConversationBusy));
        assert_eq!(a.follow_up.why_not, Some(WhyNot::CanResubmit));
        // Another reason doesn't wait on the conversation.
        let mut other = ended(Failed, Some("interrupted"));
        other.resubmittable = Some(true);
        assert!(other.actions_with(&busy).resubmit.allowed);
    }
}

/// Which side of a re-verification this device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReverifySide {
    /// This device's user started it.
    Initiator,
    /// The other device's user started it.
    Responder,
}

/// Where a re-verification with one device is (pairing.md § Re-verifying
/// an existing pair), for the pair's settings and the incoming prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum ReverifyStage {
    /// Initiator: the request is sent; waiting for the other user to
    /// accept on their device (up to 15 minutes).
    WaitingForPeer,
    /// Responder: ask "Is <name>'s user with you to compare safety words
    /// now?" with Accept and Decline. Nothing is sent until Accept.
    Prompt,
    /// Responder: accepted; waiting for the other device's reveal (2
    /// minutes from the relay taking this device's nonce).
    WaitingForReveal,
    /// Compare these words (labelled "v2") with the other screen, then
    /// *Match* or *Doesn't match*.
    Compare {
        /// The six words.
        words: Vec<String>,
        /// Always 2: shown as "Safety words · v2".
        code_version: u8,
    },
    /// Ended.
    Done {
        /// `match`, `mismatch`, `declined`, `cancelled`, `timeout`,
        /// `bad_commitment`, `incomplete`, `busy`, `rate_limited`,
        /// `stale_key`, `unsupported` (the other device needs to update),
        /// `out_of_order` (the other device sent `match` before this one
        /// showed its words: ended, nothing changed) or `other` (a result
        /// from the other device this build doesn't know). `match` is
        /// only ever this device's own user's answer (`by_peer: false`),
        /// and the only outcome after which the pair is verified.
        outcome: String,
        /// The other device ended it (its result), not this one.
        by_peer: bool,
        /// What to tell the user.
        message: String,
        /// This device's record of the pair is now flagged unverified.
        flagged: bool,
    },
}

/// A re-verification with one paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverifyView {
    /// The other device.
    pub device_id: String,
    /// Its name, as pinned. Untrusted text.
    pub name: Option<String>,
    /// The session (a `UUIDv7`).
    pub session: String,
    pub side: ReverifySide,
    #[serde(flatten)]
    pub stage: ReverifyStage,
    /// When the current step ends by itself unless it moves on first
    /// (RFC 3339, UTC): the limit the session's own clock enforces, never
    /// an estimate. `waiting_for_peer` and `prompt`: 15 minutes from the
    /// request. `waiting_for_reveal`: 2 minutes from the relay taking this
    /// device's nonce (until it has, 15 minutes from the user's accept).
    /// `compare`: 15 minutes from when the words appeared. Absent once the
    /// session is `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The other device reported that its check failed (`mismatch`,
    /// `bad_commitment` or `incomplete`): shown as a warning (at the
    /// terminal: "<name>'s side said the six words were different, or its
    /// check failed. Nothing was confirmed."). It never changes this
    /// device's record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_warning: Option<String>,
}

#[cfg(test)]
mod mode3_word_tests {
    use super::reason;

    #[test]
    fn mode3_refusals_name_their_command() {
        for (code, command) in [
            ("mode3_mismatch", "`batonly agent mode3 approve`"),
            (reason::MODE3_NOT_OWN_DEVICE, "`batonly connector own`"),
        ] {
            let said = reason::explain(code).unwrap();
            assert!(said.contains(command), "{said}");
        }
    }
}
