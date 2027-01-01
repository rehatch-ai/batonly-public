//! Wire protocol types: A2A envelopes and the task lifecycle, as defined in
//! `docs/protocol/` (#36).

use serde::{Deserialize, Serialize};

/// A machine-readable task reason (`reason` in the Batonly task metadata,
/// [errors.md § Task reasons](../../../docs/protocol/errors.md#task-reasons)).
///
/// The set is open on the wire (new reasons may be added within version 1);
/// this enum holds the reasons version 1 defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
#[allow(missing_docs)] // each variant is its wire name; errors.md gives the meaning
pub enum TaskReason {
    AwaitingProviderApproval,
    AwaitingRequesterInput,
    GrantUnknown,
    GrantRevoked,
    GrantExpired,
    AgentNotShared,
    SkillDenied,
    /// A task with no skill, and the grant's plain-chat policy itself is
    /// `never` (#444).
    PlainChatDenied,
    SkillUnknown,
    ModeNotAllowed,
    CapsExceedGrant,
    CapsMissing,
    CredentialMissing,
    ConcurrencyLimit,
    InputTooLarge,
    InputHiddenText,
    ApprovalDenied,
    ApprovalTimeout,
    NotResubmittable,
    CanceledByRequester,
    CanceledByProvider,
    SharingPaused,
    /// B is changing its own device key (#279): a new task is refused with this.
    ProviderRotating,
    /// B changed (or is changing) its own device key (#279): the task ends with this.
    /// Never `peer_key_rotated`, which A reads as "A rotated".
    ProviderKeyRotated,
    Interrupted,
    RuntimeNotReady,
    RuntimeError,
    RuntimeRateLimited,
    RuntimeResponseTooLarge,
    RuntimeUnavailable,
    ContextBusyTimeout,
    InputTimeout,
    CapSpend,
    CapWallClock,
    CapTurns,
    KeyLimit,
    KeyExpired,
    KeyRevoked,
    UpstreamBudget,
    Undelivered,
    PeerUnpaired,
    PeerKeyRotated,
    PeerUnverified,
    PeerKeyUnusable,
    Mode3Mismatch,
    Mode3NotOwnDevice,
    SandboxUnavailable,
    /// A starter candidate with no free task left for the requester and
    /// agent ([starter-tasks.md § 4.2](../../../docs/protocol/starter-tasks.md#42-admission)).
    StarterUsedUp,
    /// Starter tasks are not available on B's side now.
    StarterUnavailable,
    /// The reply check withheld the agent's reply (#846): `FAILED`, not
    /// resubmittable. B sets it once the check enforces; nothing does yet.
    ReplyWithheld,
    /// The reply check could not run (#846): `FAILED`, resubmittable.
    ReplyCheckUnavailable,
    /// A first pass under a skill that is a card carries no `card`
    /// ([card.md](../../../docs/protocol/card.md), rule 2).
    CardNeeded,
    /// The card's sentence changed since the pass's `card_revision`, the
    /// gap count does not match, or a gap is empty (card.md, rules 4 and 6).
    CardGaps,
    /// A file where none may go (card.md, rule 8).
    CardFileNotAllowed,
    /// "Ask for a change" names a card that is gone (card.md, rule 3).
    CardGone,
    /// The boxed agent's owner sign-in is missing, empty or unusable.
    SignInRequired,
}

impl TaskReason {
    /// Every reason, in declaration order (errors.md § Task reasons lists
    /// these and the reasons only A's app sets; a test in `batonly-client`
    /// compares them).
    pub const ALL: [Self; 56] = [
        Self::AwaitingProviderApproval,
        Self::AwaitingRequesterInput,
        Self::GrantUnknown,
        Self::GrantRevoked,
        Self::GrantExpired,
        Self::AgentNotShared,
        Self::SkillDenied,
        Self::PlainChatDenied,
        Self::SkillUnknown,
        Self::ModeNotAllowed,
        Self::CapsExceedGrant,
        Self::CapsMissing,
        Self::CredentialMissing,
        Self::ConcurrencyLimit,
        Self::InputTooLarge,
        Self::InputHiddenText,
        Self::ApprovalDenied,
        Self::ApprovalTimeout,
        Self::NotResubmittable,
        Self::CanceledByRequester,
        Self::CanceledByProvider,
        Self::SharingPaused,
        Self::ProviderRotating,
        Self::ProviderKeyRotated,
        Self::Interrupted,
        Self::RuntimeNotReady,
        Self::RuntimeError,
        Self::RuntimeRateLimited,
        Self::RuntimeResponseTooLarge,
        Self::RuntimeUnavailable,
        Self::ContextBusyTimeout,
        Self::InputTimeout,
        Self::CapSpend,
        Self::CapWallClock,
        Self::CapTurns,
        Self::KeyLimit,
        Self::KeyExpired,
        Self::KeyRevoked,
        Self::UpstreamBudget,
        Self::Undelivered,
        Self::PeerUnpaired,
        Self::PeerKeyRotated,
        Self::PeerUnverified,
        Self::PeerKeyUnusable,
        Self::Mode3Mismatch,
        Self::Mode3NotOwnDevice,
        Self::SandboxUnavailable,
        Self::StarterUsedUp,
        Self::StarterUnavailable,
        Self::ReplyWithheld,
        Self::ReplyCheckUnavailable,
        Self::CardNeeded,
        Self::CardGaps,
        Self::CardFileNotAllowed,
        Self::CardGone,
        Self::SignInRequired,
    ];

    /// The reason as it appears on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingProviderApproval => "awaiting_provider_approval",
            Self::AwaitingRequesterInput => "awaiting_requester_input",
            Self::GrantUnknown => "grant_unknown",
            Self::GrantRevoked => "grant_revoked",
            Self::GrantExpired => "grant_expired",
            Self::AgentNotShared => "agent_not_shared",
            Self::SkillDenied => "skill_denied",
            Self::PlainChatDenied => "plain_chat_denied",
            Self::SkillUnknown => "skill_unknown",
            Self::ModeNotAllowed => "mode_not_allowed",
            Self::CapsExceedGrant => "caps_exceed_grant",
            Self::CapsMissing => "caps_missing",
            Self::CredentialMissing => "credential_missing",
            Self::ConcurrencyLimit => "concurrency_limit",
            Self::InputTooLarge => "input_too_large",
            Self::InputHiddenText => "input_hidden_text",
            Self::ApprovalDenied => "approval_denied",
            Self::ApprovalTimeout => "approval_timeout",
            Self::NotResubmittable => "not_resubmittable",
            Self::CanceledByRequester => "canceled_by_requester",
            Self::CanceledByProvider => "canceled_by_provider",
            Self::SharingPaused => "sharing_paused",
            Self::ProviderRotating => "provider_rotating",
            Self::ProviderKeyRotated => "provider_key_rotated",
            Self::Interrupted => "interrupted",
            Self::RuntimeNotReady => "runtime_not_ready",
            Self::RuntimeError => "runtime_error",
            Self::RuntimeRateLimited => "runtime_rate_limited",
            Self::RuntimeResponseTooLarge => "runtime_response_too_large",
            Self::RuntimeUnavailable => "runtime_unavailable",
            Self::ContextBusyTimeout => "context_busy_timeout",
            Self::InputTimeout => "input_timeout",
            Self::CapSpend => "cap_spend",
            Self::CapWallClock => "cap_wall_clock",
            Self::CapTurns => "cap_turns",
            Self::KeyLimit => "key_limit",
            Self::KeyExpired => "key_expired",
            Self::KeyRevoked => "key_revoked",
            Self::UpstreamBudget => "upstream_budget",
            Self::Undelivered => "undelivered",
            Self::PeerUnpaired => "peer_unpaired",
            Self::PeerKeyRotated => "peer_key_rotated",
            Self::PeerUnverified => "peer_unverified",
            Self::PeerKeyUnusable => "peer_key_unusable",
            Self::Mode3Mismatch => "mode3_mismatch",
            Self::Mode3NotOwnDevice => "mode3_not_own_device",
            Self::SandboxUnavailable => "sandbox_unavailable",
            Self::StarterUsedUp => "starter_used_up",
            Self::StarterUnavailable => "starter_unavailable",
            Self::ReplyWithheld => "reply_withheld",
            Self::ReplyCheckUnavailable => "reply_check_unavailable",
            Self::CardNeeded => "card_needed",
            Self::CardGaps => "card_gaps",
            Self::CardFileNotAllowed => "card_file_not_allowed",
            Self::CardGone => "card_gone",
            Self::SignInRequired => "sign_in_required",
        }
    }
}

impl std::fmt::Display for TaskReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A2A JSON-RPC error code for invalid params (`-32602`), used for follow-up
/// messages the grant no longer allows ([errors.md § A2A JSON-RPC
/// errors](../../../docs/protocol/errors.md#a2a-json-rpc-errors)).
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;

#[cfg(test)]
mod tests {
    use super::*;

    /// `ALL` holds every variant once: a new variant stops `index`
    /// compiling until it is given a place here and in `ALL`.
    #[test]
    fn all_lists_every_reason() {
        fn index(r: TaskReason) -> usize {
            use TaskReason as R;
            match r {
                R::AwaitingProviderApproval => 0,
                R::AwaitingRequesterInput => 1,
                R::GrantUnknown => 2,
                R::GrantRevoked => 3,
                R::GrantExpired => 4,
                R::AgentNotShared => 5,
                R::SkillDenied => 6,
                R::PlainChatDenied => 7,
                R::SkillUnknown => 8,
                R::ModeNotAllowed => 9,
                R::CapsExceedGrant => 10,
                R::CapsMissing => 11,
                R::CredentialMissing => 12,
                R::ConcurrencyLimit => 13,
                R::InputTooLarge => 14,
                R::InputHiddenText => 15,
                R::ApprovalDenied => 16,
                R::ApprovalTimeout => 17,
                R::NotResubmittable => 18,
                R::CanceledByRequester => 19,
                R::CanceledByProvider => 20,
                R::SharingPaused => 21,
                R::ProviderRotating => 22,
                R::ProviderKeyRotated => 23,
                R::Interrupted => 24,
                R::RuntimeNotReady => 25,
                R::RuntimeError => 26,
                R::RuntimeRateLimited => 27,
                R::RuntimeResponseTooLarge => 28,
                R::RuntimeUnavailable => 29,
                R::ContextBusyTimeout => 30,
                R::InputTimeout => 31,
                R::CapSpend => 32,
                R::CapWallClock => 33,
                R::CapTurns => 34,
                R::KeyLimit => 35,
                R::KeyExpired => 36,
                R::KeyRevoked => 37,
                R::UpstreamBudget => 38,
                R::Undelivered => 39,
                R::PeerUnpaired => 40,
                R::PeerKeyRotated => 41,
                R::PeerUnverified => 42,
                R::PeerKeyUnusable => 43,
                R::Mode3Mismatch => 44,
                R::Mode3NotOwnDevice => 45,
                R::SandboxUnavailable => 46,
                R::StarterUsedUp => 47,
                R::StarterUnavailable => 48,
                R::ReplyWithheld => 49,
                R::ReplyCheckUnavailable => 50,
                R::CardNeeded => 51,
                R::CardGaps => 52,
                R::CardFileNotAllowed => 53,
                R::CardGone => 54,
                R::SignInRequired => 55,
            }
        }
        for (i, r) in TaskReason::ALL.into_iter().enumerate() {
            assert_eq!(index(r), i, "{r}");
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
        }
    }

    #[test]
    fn serde_name_matches_as_str() {
        for r in [
            TaskReason::GrantRevoked,
            TaskReason::CapsExceedGrant,
            TaskReason::AwaitingProviderApproval,
            TaskReason::RuntimeResponseTooLarge,
            TaskReason::Undelivered,
            TaskReason::InputHiddenText,
            TaskReason::PeerUnpaired,
            TaskReason::PeerKeyRotated,
            TaskReason::PeerUnverified,
            TaskReason::PeerKeyUnusable,
            TaskReason::Mode3Mismatch,
            TaskReason::Mode3NotOwnDevice,
            TaskReason::SandboxUnavailable,
            TaskReason::StarterUsedUp,
            TaskReason::StarterUnavailable,
            TaskReason::ReplyWithheld,
            TaskReason::ReplyCheckUnavailable,
            TaskReason::SharingPaused,
            TaskReason::ProviderRotating,
            TaskReason::ProviderKeyRotated,
            TaskReason::ContextBusyTimeout,
            TaskReason::PlainChatDenied,
            TaskReason::CardNeeded,
            TaskReason::CardGaps,
            TaskReason::CardFileNotAllowed,
            TaskReason::CardGone,
            TaskReason::SignInRequired,
        ] {
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
        }
    }
}
