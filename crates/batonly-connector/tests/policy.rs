//! Grant policy engine: every admission step, approvals and follow-ups.

mod common;

use batonly_connector::policy::{
    AdmissionContext, AgentOffer, ApprovalOutcome, Decision, FollowUpRejection,
    JSONRPC_TASK_NOT_FOUND, Mode3Context, TaskRequest, admit, approval_deadline_passed,
    check_follow_up, check_request, input_timed_out, recheck_after_wait, resolve_pending_approval,
    skill_needs_approval,
};
use batonly_core::grant::{Caps, Grant, GrantStatus, SkillPolicy};
use batonly_core::mode3::{CardResources, Platform};
use batonly_core::protocol::{JSONRPC_INVALID_PARAMS, TaskReason};
use batonly_core::types::{Mode, Timestamp};
use common::{card_sandbox, grant, mode3_block, now, offer, request, ts};
use serde_json::{Value, json};

fn ctx(offer: &batonly_connector::policy::AgentOffer) -> AdmissionContext<'_> {
    AdmissionContext {
        now: now(),
        open_tasks: 0,
        offer,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    }
}

fn reason_of(g: Option<&Grant>, r: &TaskRequest) -> Option<TaskReason> {
    let o = offer();
    match admit(g, r, &ctx(&o)).decision {
        Decision::Reject { reason, .. } => Some(reason),
        _ => None,
    }
}

#[test]
fn valid_mode2_request_is_admitted_with_effective_caps() {
    let g = grant();
    let o = offer();
    let a = admit(Some(&g), &request(), &ctx(&o));
    assert_eq!(a.evaluated_revision, Some(3));
    assert!(!a.send_current_grant);
    let Decision::Admit { effective_caps } = a.decision else {
        panic!("{a:?}")
    };
    // A's values where set, the grant's (after the agent's override) elsewhere.
    assert_eq!(effective_caps.spend_usd.unwrap().as_str(), "0.50");
    assert_eq!(effective_caps.wall_clock_s, Some(1800));
    assert_eq!(effective_caps.turns, Some(400));
}

#[test]
fn mode1_effective_caps_carry_wall_clock_only() {
    let g = grant();
    let mut r = request();
    r.mode = Mode::BHosts;
    r.caps = None;
    r.credential = None;
    let o = offer();
    let Decision::Admit { effective_caps } = admit(Some(&g), &r, &ctx(&o)).decision else {
        panic!()
    };
    assert_eq!(
        effective_caps,
        Caps {
            spend_usd: None,
            wall_clock_s: Some(3600),
            turns: None
        }
    );
}

#[test]
fn step1_grant_unknown() {
    let g = grant();
    assert_eq!(reason_of(None, &request()), Some(TaskReason::GrantUnknown));
    // The sender is not the grant's requester (B itself, here).
    let mut r = request();
    r.sender = g.provider.clone();
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::GrantUnknown));
    // The caller looked up another grant.
    let mut r = request();
    r.grant_id = "019a7a3e-4000-7000-8000-0000000000ff".parse().unwrap();
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::GrantUnknown));
}

#[test]
fn step1_revision_ahead_of_b_is_refused_and_resynced() {
    let g = grant();
    let mut r = request();
    r.grant_revision = 4;
    let o = offer();
    let a = admit(Some(&g), &r, &ctx(&o));
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::GrantUnknown,
            ..
        }
    ));
    assert!(a.send_current_grant);
}

#[test]
fn step1_stale_revision_is_evaluated_against_current_and_resynced() {
    let g = grant();
    let mut r = request();
    r.grant_revision = 2;
    let o = offer();
    let a = admit(Some(&g), &r, &ctx(&o));
    assert!(matches!(a.decision, Decision::Admit { .. }));
    assert!(a.send_current_grant);
    assert_eq!(a.evaluated_revision, Some(3));
    // Rejected only if the current revision forbids it.
    r.skill_id = Some("shell".into());
    let a = admit(Some(&g), &r, &ctx(&o));
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::SkillDenied,
            ..
        }
    ));
    assert!(a.send_current_grant);
}

#[test]
fn step1_revoked() {
    let mut g = grant();
    g.status = GrantStatus::Revoked;
    assert_eq!(
        reason_of(Some(&g), &request()),
        Some(TaskReason::GrantRevoked)
    );
}

#[test]
fn step1_expired_at_and_after_expires_at() {
    let g = grant();
    let o = offer();
    let at = |t| AdmissionContext {
        now: ts(t),
        open_tasks: 0,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    // Mode 1, so A's Mode 2 key expiry does not interfere.
    let mut r1 = request();
    r1.mode = Mode::BHosts;
    r1.credential = None;
    let request = || r1.clone();
    let d = |t| admit(Some(&g), &request(), &at(t)).decision;
    assert!(matches!(d("2027-02-11T23:59:59Z"), Decision::Admit { .. }));
    for t in ["2027-02-12T00:00:00Z", "2027-03-01T00:00:00Z"] {
        assert!(
            matches!(
                d(t),
                Decision::Reject {
                    reason: TaskReason::GrantExpired,
                    ..
                }
            ),
            "{t}"
        );
    }
    // No expiry.
    let mut forever = grant();
    forever.expires_at = None;
    assert!(matches!(
        admit(Some(&forever), &request(), &at("2099-01-01T00:00:00Z")).decision,
        Decision::Admit { .. }
    ));
}

#[test]
fn step2_agent_not_shared() {
    let mut r = request();
    r.agent_id = "main".into();
    assert_eq!(
        reason_of(Some(&grant()), &r),
        Some(TaskReason::AgentNotShared)
    );
}

#[test]
fn step3_skill_policies() {
    let g = grant();
    let mut r = request();
    // Listed `never`.
    r.skill_id = Some("shell".into());
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::SkillDenied));
    // Not listed, default `never` (checked before the agent's own skills).
    r.skill_id = Some("delete-files".into());
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::SkillDenied));
    // No skill named, and the grant has no `plain_chat` (issued before
    // #444): the default policy (`never`) is the plain-chat policy.
    r.skill_id = None;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::PlainChatDenied));
}

/// A request for a task naming `skill` (or none) in `mode`, Mode 2 with its
/// key and caps, Mode 1 and 3 without.
fn task_in(skill: Option<&str>, mode: Mode) -> TaskRequest {
    let mut r = request();
    r.skill_id = skill.map(str::to_owned);
    if mode != Mode::APaysTokens {
        r.mode = mode;
        r.caps = None;
        r.credential = None;
    }
    r
}

fn decide_with(g: &Grant, o: &AgentOffer, skill: Option<&str>, mode: Mode) -> Decision {
    admit(Some(g), &task_in(skill, mode), &ctx(o)).decision
}

fn rejected_with(d: &Decision) -> Option<TaskReason> {
    match d {
        Decision::Reject { reason, .. } => Some(*reason),
        _ => None,
    }
}

/// #444: a task with no skill takes the grant's `plain_chat`, else its
/// `default_skill_policy`; a task naming a skill never uses `plain_chat`.
#[test]
fn step3_plain_chat_policy() {
    let o = offer();
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        let mut g = grant();
        // `plain_chat` wins over the default (`never` in this grant).
        g.agents[0].plain_chat = Some(SkillPolicy::Auto);
        assert!(matches!(
            decide_with(&g, &o, None, mode),
            Decision::Admit { .. }
        ));
        g.agents[0].plain_chat = Some(SkillPolicy::Ask);
        assert!(matches!(
            decide_with(&g, &o, None, mode),
            Decision::NeedsApproval { .. }
        ));
        g.agents[0].plain_chat = Some(SkillPolicy::Never);
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::PlainChatDenied)
        );
        // A named skill keeps its own policy, whatever plain chat says.
        assert!(matches!(
            decide_with(&g, &o, Some("summarise"), mode),
            Decision::Admit { .. }
        ));
        g.agents[0].plain_chat = Some(SkillPolicy::Auto);
        assert_eq!(
            rejected_with(&decide_with(&g, &o, Some("delete-files"), mode)),
            Some(TaskReason::SkillDenied),
            "an unlisted skill takes the default, not plain_chat"
        );
        // Absent: the default is the plain-chat policy.
        g.agents[0].plain_chat = None;
        for (default, want) in [
            (SkillPolicy::Auto, None),
            (SkillPolicy::Never, Some(TaskReason::PlainChatDenied)),
        ] {
            g.agents[0].default_skill_policy = default;
            assert_eq!(rejected_with(&decide_with(&g, &o, None, mode)), want);
        }
        g.agents[0].default_skill_policy = SkillPolicy::Ask;
        assert!(matches!(
            decide_with(&g, &o, None, mode),
            Decision::NeedsApproval { .. }
        ));
    }
}

/// #444 with #427: in Modes 1 and 2 a loaded skill's `ask` or `never`
/// applies to plain chat too, whatever `plain_chat` says (strictest wins).
#[test]
fn step3_loaded_skills_apply_to_plain_chat() {
    let mut g = grant();
    g.agents[0].plain_chat = Some(SkillPolicy::Auto);
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        let mut o = offer();
        o.loaded.insert("summarise".into()); // auto
        assert!(matches!(
            decide_with(&g, &o, None, mode),
            Decision::Admit { .. }
        ));
        o.loaded.insert("send-email".into()); // ask
        assert!(
            matches!(
                decide_with(&g, &o, None, mode),
                Decision::NeedsApproval { .. }
            ),
            "{mode:?}"
        );
        o.loaded.insert("shell".into()); // never
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::SkillDenied),
            "{mode:?}"
        );
        // An unlisted loaded skill takes the default (`never` here).
        let mut o = offer();
        o.loaded.insert("unlisted".into());
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::SkillDenied),
            "{mode:?}"
        );
    }
}

/// #44: an old grant that omits a skill switched on later (its default is
/// `never`) does not inherit that skill from the connector's loaded set.
/// When admission is given the requester's carried loaded set (the old
/// skills only), the old card and "Something else" are admitted while a
/// carried loaded `never` still refuses every Mode 1/2 task.
#[test]
fn step3_old_grant_uses_the_requesters_carried_loaded_set() {
    let mut g = grant();
    // `summarise` is an old card (`auto`); `tone` is not named (default
    // `never`); "Something else" is on.
    g.agents[0].plain_chat = Some(SkillPolicy::Auto);
    assert!(!g.agents[0].skills.contains_key("tone"));
    let mut o = offer();
    // The requester's copy carries the old skill only; `tone` is absent.
    o.loaded = ["summarise".to_owned()].into_iter().collect();
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        // The old card works.
        assert!(matches!(
            decide_with(&g, &o, Some("summarise"), mode),
            Decision::Admit { .. }
        ));
        // "Something else" (plain chat) works too.
        assert!(matches!(
            decide_with(&g, &o, None, mode),
            Decision::Admit { .. }
        ));
        // The new skill cannot be reached by name: the old grant does not
        // list it, so its default `never` refuses it.
        assert_eq!(
            rejected_with(&decide_with(&g, &o, Some("tone"), mode)),
            Some(TaskReason::SkillDenied),
            "{mode:?}"
        );
    }
    // The safety rule stays: a skill the copy genuinely loads, and the
    // grant marks `never` (`shell` in the example grant), still refuses
    // every Mode 1/2 task, plain chat included.
    o.loaded.insert("shell".to_owned());
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        for skill in [None, Some("summarise")] {
            assert_eq!(
                rejected_with(&decide_with(&g, &o, skill, mode)),
                Some(TaskReason::SkillDenied),
                "{mode:?} {skill:?}"
            );
        }
    }
}

/// #44: on a per-requester agent a named skill outside the requester's
/// copy carried set is `skill_unknown` even when the grant's default would
/// be `ask` or `auto`; the copy has no text for it, so it can be neither
/// approved into running nor admitted. Explicitly listed skills remain
/// known; a shared offer (no carried set) keeps the connector-wide set.
#[test]
fn step3_per_requester_unknown_skill_uses_the_carried_set() {
    let mut g = grant();
    // `tone` is not named in the grant; old grants take the default.
    for default in [SkillPolicy::Ask, SkillPolicy::Auto] {
        g.agents[0].default_skill_policy = default;
        let mut r = request();
        r.skill_id = Some("tone".into());
        r.mode = Mode::BHosts;
        r.caps = None;
        r.credential = None;
        // The connector-wide offer knows `tone`, but the old friend's copy
        // carries only `summarise`.
        let mut o = offer();
        o.skills.insert("tone".into());
        o.carried_skills = Some(["summarise".to_owned()].into_iter().collect());
        assert_eq!(
            rejected_with(&admit(Some(&g), &r, &ctx(&o)).decision),
            Some(TaskReason::SkillUnknown),
            "{default:?}"
        );
        // A skill the copy carries is known (and takes its grant policy).
        r.skill_id = Some("summarise".into());
        assert!(matches!(
            admit(Some(&g), &r, &ctx(&o)).decision,
            Decision::Admit { .. } | Decision::NeedsApproval { .. }
        ));
    }
    // Empty carried set with the grant explicitly listing `summarise`: the
    // legacy empty-copy shape knows that listed skill; an unlisted skill is
    // still unknown, and an unreadable copy record fails closed for both.
    let mut g = grant();
    g.agents[0]
        .skills
        .insert("summarise".into(), SkillPolicy::Auto);
    g.agents[0].default_skill_policy = SkillPolicy::Ask;
    let mut r = request();
    r.mode = Mode::BHosts;
    r.caps = None;
    r.credential = None;
    let mut o = offer();
    o.skills.insert("tone".into());
    o.carried_skills = Some(std::collections::BTreeSet::new());
    r.skill_id = Some("summarise".into());
    assert!(matches!(
        admit(Some(&g), &r, &ctx(&o)).decision,
        Decision::Admit { .. }
    ));
    r.skill_id = Some("tone".into());
    assert_eq!(
        rejected_with(&admit(Some(&g), &r, &ctx(&o)).decision),
        Some(TaskReason::SkillUnknown)
    );
    o.carried_unreadable = true;
    r.skill_id = Some("summarise".into());
    assert_eq!(
        rejected_with(&admit(Some(&g), &r, &ctx(&o)).decision),
        Some(TaskReason::SkillUnknown)
    );
    // Shared offer (no carried set): the connector-wide offered set is used.
    let mut g = grant();
    g.agents[0].default_skill_policy = SkillPolicy::Auto;
    let mut r = request();
    r.skill_id = Some("tone".into());
    r.mode = Mode::BHosts;
    r.caps = None;
    r.credential = None;
    let mut o = offer();
    o.skills.insert("tone".into());
    assert!(matches!(
        admit(Some(&g), &r, &ctx(&o)).decision,
        Decision::Admit { .. }
    ));
}

/// #444, task-lifecycle.md rule 3: the task's own policy first
/// (`plain_chat_denied`, or `skill_denied` for a named skill), then the
/// loaded skills (`skill_denied`), then `skill_unknown`.
#[test]
fn step3_reason_order() {
    let mut g = grant();
    let mut o = offer();
    o.loaded.insert("shell".into()); // never
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        // Plain chat `never` and a loaded `never`: plain_chat_denied.
        g.agents[0].plain_chat = Some(SkillPolicy::Never);
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::PlainChatDenied)
        );
        // So with no plain_chat and a `never` default.
        g.agents[0].plain_chat = None;
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::PlainChatDenied)
        );
        // Plain chat allowed: the loaded `never` refuses it.
        g.agents[0].plain_chat = Some(SkillPolicy::Auto);
        assert_eq!(
            rejected_with(&decide_with(&g, &o, None, mode)),
            Some(TaskReason::SkillDenied)
        );
        // A skill the agent does not have, under a loaded `never`: the
        // loaded skill first.
        let mut wide = g.clone();
        wide.agents[0].default_skill_policy = SkillPolicy::Auto;
        wide.agents[0]
            .skills
            .insert("shell".into(), SkillPolicy::Never);
        assert_eq!(
            rejected_with(&decide_with(&wide, &o, Some("not-a-skill"), mode)),
            Some(TaskReason::SkillDenied)
        );
        // Nothing loaded: skill_unknown.
        assert_eq!(
            rejected_with(&decide_with(&wide, &offer(), Some("not-a-skill"), mode)),
            Some(TaskReason::SkillUnknown)
        );
    }
}

/// #444: Mode 3 loads no skill text, so there the plain-chat policy alone
/// applies; its own `never` still refuses before the template and relay
/// checks (rule 3), after the own-device check.
#[test]
fn step3_mode3_plain_chat_ignores_loaded_skills() {
    let mut g = grant();
    let mut o = offer();
    o.loaded.insert("shell".into()); // never, but not loaded in Mode 3
    o.modes.insert(Mode::AHostsExecution);
    g.agents[0].modes.push(Mode::AHostsExecution);
    g.agents[0].plain_chat = Some(SkillPolicy::Auto);
    // Mode 3 is refused for the mode (here: the pair is not held as
    // own-device), not for the loaded skill. Use a mode3_ctx so we
    // reach past the relay/template checks.
    let r = task_in(None, Mode::AHostsExecution);
    assert_eq!(
        rejected_with(&admit(Some(&g), &r, &mode3_ctx(&o, false, false)).decision),
        Some(TaskReason::Mode3NotOwnDevice)
    );
    assert!(!skill_needs_approval(
        Some(&g),
        "research",
        None,
        Mode::AHostsExecution,
        &o
    ));
    // Its own `never` refuses a pair B holds; a pair B does not hold gets
    // the own-device answer first and learns nothing of the policy.
    g.agents[0].plain_chat = Some(SkillPolicy::Never);
    assert_eq!(
        rejected_with(&admit(Some(&g), &r, &mode3_ctx(&o, true, true)).decision),
        Some(TaskReason::PlainChatDenied)
    );
    assert_eq!(
        rejected_with(&decide_with(&g, &o, None, Mode::AHostsExecution)),
        Some(TaskReason::Mode3NotOwnDevice)
    );
}

/// #444: A's answers on an open plain-chat task follow the same effective
/// policy as admission: the plain-chat policy (else the default) and, in
/// Modes 1 and 2, every loaded skill's.
#[test]
fn answers_on_a_plain_chat_task_follow_the_plain_chat_policy() {
    let needs =
        |g: &Grant, o: &AgentOffer, mode| skill_needs_approval(Some(g), "research", None, mode, o);
    let mut g = grant();
    let mut o = offer();
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        g.agents[0].plain_chat = Some(SkillPolicy::Auto);
        assert!(!needs(&g, &o, mode));
        g.agents[0].plain_chat = Some(SkillPolicy::Ask);
        assert!(needs(&g, &o, mode));
        g.agents[0].plain_chat = Some(SkillPolicy::Never);
        assert!(needs(&g, &o, mode));
        // Absent: the default (`never` in this grant).
        g.agents[0].plain_chat = None;
        assert!(needs(&g, &o, mode));
        g.agents[0].default_skill_policy = SkillPolicy::Auto;
        assert!(!needs(&g, &o, mode));
        // A loaded `ask` skill makes plain chat's answers wait too.
        g.agents[0].plain_chat = Some(SkillPolicy::Auto);
        o.loaded.insert("send-email".into());
        assert!(needs(&g, &o, mode));
        o.loaded.clear();
        g.agents[0].default_skill_policy = SkillPolicy::Never;
    }
}

#[test]
fn step3_skill_unknown_to_the_agent() {
    let mut g = grant();
    g.agents[0].default_skill_policy = SkillPolicy::Auto;
    let mut r = request();
    r.skill_id = Some("not-a-skill".into());
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::SkillUnknown));
    // Listed `auto` in the grant, but the runtime's agent lacks it.
    let mut o = offer();
    o.skills.remove("summarise");
    let a = admit(Some(&g), &request(), &ctx(&o));
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::SkillUnknown,
            ..
        }
    ));
    // No skill named, default `auto`: admitted.
    r.skill_id = None;
    assert_eq!(reason_of(Some(&g), &r), None);
}

/// #427: the runtime gives the model every loaded shared skill whichever
/// skill a task names, so in Modes 1 and 2 the policy of every loaded skill
/// applies to every task for the agent, and the strictest one wins.
#[test]
fn step3_loaded_skills_policies_apply_to_every_task() {
    let mut g = grant();
    // A permissive default: a task naming no skill would run at once.
    g.agents[0].default_skill_policy = SkillPolicy::Auto;
    let decide = |o: &batonly_connector::policy::AgentOffer, skill: Option<&str>, mode: Mode| {
        let mut r = request();
        r.skill_id = skill.map(str::to_owned);
        if mode == Mode::BHosts {
            r.mode = Mode::BHosts;
            r.caps = None;
            r.credential = None;
        }
        admit(Some(&g), &r, &ctx(o)).decision
    };
    let refused = |d: &Decision| {
        matches!(
            d,
            Decision::Reject {
                reason: TaskReason::SkillDenied,
                ..
            }
        )
    };
    for mode in [Mode::BHosts, Mode::APaysTokens] {
        // Nothing loaded, or only `auto` skills: as before.
        let mut o = offer();
        assert!(matches!(decide(&o, None, mode), Decision::Admit { .. }));
        o.loaded.insert("summarise".into());
        assert!(matches!(decide(&o, None, mode), Decision::Admit { .. }));
        assert!(matches!(
            decide(&o, Some("summarise"), mode),
            Decision::Admit { .. }
        ));
        // A loaded skill the grant marks `never`: no task for this agent,
        // with no skill named or naming another one.
        o.loaded.insert("shell".into());
        assert!(refused(&decide(&o, None, mode)), "{mode:?}");
        assert!(refused(&decide(&o, Some("summarise"), mode)), "{mode:?}");
        // A loaded `ask` skill: every task waits for B.
        let mut o = offer();
        o.loaded
            .extend(["summarise".to_owned(), "send-email".to_owned()]);
        for skill in [None, Some("summarise")] {
            assert!(
                matches!(decide(&o, skill, mode), Decision::NeedsApproval { .. }),
                "{mode:?} {skill:?}"
            );
        }
    }
    // A loaded skill unlisted in the grant takes its default.
    let mut o = offer();
    o.loaded.insert("unlisted".into());
    assert!(matches!(
        decide(&o, None, Mode::BHosts),
        Decision::Admit { .. }
    ));
    let mut strict = g.clone();
    strict.agents[0].default_skill_policy = SkillPolicy::Never;
    let mut r = request();
    r.skill_id = Some("summarise".into());
    assert!(matches!(
        admit(Some(&strict), &r, &ctx(&o)).decision,
        Decision::Reject {
            reason: TaskReason::SkillDenied,
            ..
        }
    ));
}

#[test]
fn step3_ask_waits_for_b_with_a_deadline() {
    let g = grant();
    let mut r = request();
    r.skill_id = Some("send-email".into());
    let o = offer();
    let Decision::NeedsApproval {
        effective_caps,
        approval_deadline,
    } = admit(Some(&g), &r, &ctx(&o)).decision
    else {
        panic!()
    };
    assert_eq!(approval_deadline, ts("2026-12-02T00:00:00Z"));
    assert_eq!(effective_caps.wall_clock_s, Some(1800));
}

#[test]
fn step3_ask_does_not_bypass_later_steps() {
    let g = grant();
    let mut r = request();
    r.skill_id = Some("send-email".into());
    r.caps.as_mut().unwrap().wall_clock_s = Some(7200);
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsExceedGrant));
}

#[test]
fn step4_mode_not_allowed() {
    let g = grant();
    let mut r = request();
    r.mode = Mode::AHostsExecution;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::ModeNotAllowed));
    // Allowed by the grant but not offered by B's setup (the card).
    let mut o = offer();
    o.modes.remove(&Mode::APaysTokens);
    let a = admit(Some(&g), &request(), &ctx(&o));
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::ModeNotAllowed,
            ..
        }
    ));
}

#[test]
fn step5_caps_exceed_grant() {
    let g = grant();
    // The agent's wall-clock override (3600) replaces the grant's 14400.
    let mut r = request();
    r.caps.as_mut().unwrap().wall_clock_s = Some(3601);
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsExceedGrant));
    let mut r = request();
    r.caps.as_mut().unwrap().spend_usd = Some("2.000000000001".parse().unwrap());
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsExceedGrant));
    let mut r = request();
    r.caps.as_mut().unwrap().turns = Some(401);
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsExceedGrant));
    // Exactly at the maximum is fine; "2" equals "2.00".
    let mut r = request();
    let c = r.caps.as_mut().unwrap();
    c.spend_usd = Some("2".parse().unwrap());
    c.wall_clock_s = Some(3600);
    c.turns = Some(400);
    assert_eq!(reason_of(Some(&g), &r), None);
}

#[test]
fn step5_mode2_needs_spend_cap() {
    let g = grant();
    let mut r = request();
    r.caps = None;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsMissing));
    let mut r = request();
    r.caps.as_mut().unwrap().spend_usd = None;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsMissing));
}

#[test]
fn step6_credential() {
    let g = grant();
    let mut r = request();
    r.credential = None;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CredentialMissing));
    // Expiring within 10 minutes of now.
    let mut r = request();
    r.credential.as_mut().unwrap().expires_at = ts("2026-12-01T00:10:00Z");
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CredentialMissing));
    r.credential.as_mut().unwrap().expires_at = ts("2026-12-01T00:10:01Z");
    assert_eq!(reason_of(Some(&g), &r), None);
    // Mode 1 needs none.
    let mut r = request();
    r.mode = Mode::BHosts;
    r.credential = None;
    assert_eq!(reason_of(Some(&g), &r), None);
}

#[test]
fn step7_concurrency_limit() {
    let g = grant();
    let o = offer();
    let c = |n| AdmissionContext {
        now: now(),
        open_tasks: n,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    assert!(matches!(
        admit(Some(&g), &request(), &c(1)).decision,
        Decision::Admit { .. }
    ));
    assert!(matches!(
        admit(Some(&g), &request(), &c(2)).decision,
        Decision::Reject {
            reason: TaskReason::ConcurrencyLimit,
            ..
        }
    ));
}

#[test]
fn step8_input_too_large() {
    let g = grant();
    let mut r = request();
    r.inline_text_bytes = 32 * 1024;
    assert_eq!(reason_of(Some(&g), &r), None);
    r.inline_text_bytes += 1;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::InputTooLarge));
    let mut r = request();
    r.has_raw_parts = true;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::InputTooLarge));
}

#[test]
fn step9_tag_characters() {
    let g = grant();
    let mut r = request();
    r.has_tag_chars = true;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::InputHiddenText));
    // An earlier step decides first.
    r.has_raw_parts = true;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::InputTooLarge));
}

#[test]
fn first_failing_step_decides() {
    let mut g = grant();
    g.status = GrantStatus::Revoked;
    let mut r = request();
    r.agent_id = "main".into();
    r.has_raw_parts = true;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::GrantRevoked));
    let g = grant();
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::AgentNotShared));
    let mut r = request();
    r.mode = Mode::AHostsExecution;
    r.caps = None;
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::ModeNotAllowed));
}

fn ask_request() -> TaskRequest {
    let mut r = request();
    r.skill_id = Some("send-email".into());
    r
}

#[test]
fn approval_denied_and_timed_out() {
    let g = grant();
    let o = offer();
    for (outcome, reason) in [
        (ApprovalOutcome::Denied, TaskReason::ApprovalDenied),
        (ApprovalOutcome::TimedOut, TaskReason::ApprovalTimeout),
    ] {
        let a = resolve(Some(&g), &ask_request(), &ctx(&o), outcome);
        assert!(matches!(a.decision, Decision::Reject { reason: r, .. } if r == reason));
    }
}

#[test]
fn approval_rechecks_the_current_grant() {
    let o = offer();
    let g = grant();
    // Approved: starts, and does not count itself against the concurrency limit.
    let full = AdmissionContext {
        now: now(),
        open_tasks: 2,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    let a = resolve(Some(&g), &ask_request(), &full, ApprovalOutcome::Approved);
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
    // Revoked while B was deciding.
    let mut revoked = grant();
    revoked.status = GrantStatus::Revoked;
    revoked.revision = 4;
    let a = resolve(
        Some(&revoked),
        &ask_request(),
        &ctx(&o),
        ApprovalOutcome::Approved,
    );
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::GrantRevoked,
            ..
        }
    ));
    // Skill changed to `never` in a new revision.
    let mut changed = grant();
    changed.revision = 4;
    changed.agents[0]
        .skills
        .insert("send-email".into(), SkillPolicy::Never);
    let a = resolve(
        Some(&changed),
        &ask_request(),
        &ctx(&o),
        ApprovalOutcome::Approved,
    );
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::SkillDenied,
            ..
        }
    ));
    // A's key now expires within 10 minutes.
    let late = AdmissionContext {
        now: ts("2026-12-01T01:55:00Z"),
        open_tasks: 0,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    let a = resolve(Some(&g), &ask_request(), &late, ApprovalOutcome::Approved);
    assert!(matches!(
        a.decision,
        Decision::Reject {
            reason: TaskReason::CredentialMissing,
            ..
        }
    ));
}

#[test]
fn wait_timers() {
    let g = grant();
    let entered = now();
    let deadline = entered.plus_seconds(86_400);
    assert!(!approval_deadline_passed(
        deadline,
        ts("2026-12-01T23:59:59Z")
    ));
    assert!(approval_deadline_passed(
        deadline,
        ts("2026-12-02T00:00:00Z")
    ));
    assert!(!input_timed_out(&g, entered, ts("2026-12-01T23:59:59Z")));
    assert!(input_timed_out(&g, entered, ts("2026-12-02T00:00:00Z")));
}

#[test]
fn follow_ups() {
    let g = grant();
    let a = g.requester.clone();
    let id = g.grant_id.clone();
    assert_eq!(check_follow_up(Some(&g), &a, &id, "research"), Ok(()));
    // Expiry does not stop a running task's follow-ups.
    let mut expired = grant();
    expired.expires_at = Some(ts("2026-01-01T00:00:00Z"));
    assert_eq!(check_follow_up(Some(&expired), &a, &id, "research"), Ok(()));
    let mut revoked = grant();
    revoked.status = GrantStatus::Revoked;
    assert_eq!(
        check_follow_up(Some(&revoked), &a, &id, "research"),
        Err(FollowUpRejection {
            code: JSONRPC_INVALID_PARAMS,
            reason: Some(TaskReason::GrantRevoked)
        })
    );
    let mut unshared = grant();
    unshared.agents.clear();
    assert_eq!(
        check_follow_up(Some(&unshared), &a, &id, "research"),
        Err(FollowUpRejection {
            code: JSONRPC_INVALID_PARAMS,
            reason: Some(TaskReason::AgentNotShared)
        })
    );
    let not_found = Err(FollowUpRejection {
        code: JSONRPC_TASK_NOT_FOUND,
        reason: None,
    });
    assert_eq!(check_follow_up(None, &a, &id, "research"), not_found);
    assert_eq!(
        check_follow_up(Some(&g), &g.provider, &id, "research"),
        not_found
    );
}

/// Approval with a deadline far enough away not to matter.
fn resolve(
    g: Option<&Grant>,
    r: &TaskRequest,
    c: &AdmissionContext<'_>,
    outcome: ApprovalOutcome,
) -> batonly_connector::policy::Admission {
    resolve_pending_approval(g, r, c, outcome, ts("2030-01-01T00:00:00Z"))
}

/// Review of #85, M1: the deadline recorded at `NeedsApproval` is the only
/// one. An approval at or after it is a timeout, even if a later revision
/// lengthened `approval_s`.
#[test]
fn approval_at_or_after_the_recorded_deadline_times_out() {
    let o = offer();
    let g = grant();
    // Mode 1, so A's Mode 2 key expiring does not decide the outcome.
    let ask_request = || TaskRequest {
        mode: Mode::BHosts,
        caps: None,
        credential: None,
        ..ask_request()
    };
    let Decision::NeedsApproval {
        approval_deadline, ..
    } = admit(Some(&g), &ask_request(), &ctx(&o)).decision
    else {
        panic!()
    };
    // B lengthens the approval wait in revision 4 while the task waits.
    let mut longer = grant();
    longer.revision = 4;
    longer.timeouts.approval_s = 604_800;
    let at = |now: Timestamp| AdmissionContext {
        now,
        open_tasks: 0,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    let before = approval_deadline.plus_seconds(-1);
    let a = resolve_pending_approval(
        Some(&longer),
        &ask_request(),
        &at(before),
        ApprovalOutcome::Approved,
        approval_deadline,
    );
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
    for late in [approval_deadline, approval_deadline.plus_seconds(3600)] {
        for outcome in [ApprovalOutcome::Approved, ApprovalOutcome::Denied] {
            let a = resolve_pending_approval(
                Some(&longer),
                &ask_request(),
                &at(late),
                outcome,
                approval_deadline,
            );
            assert!(
                matches!(
                    a.decision,
                    Decision::Reject {
                        reason: TaskReason::ApprovalTimeout,
                        ..
                    }
                ),
                "{outcome:?} at {late}: {a:?}"
            );
        }
    }
    assert!(approval_deadline_passed(
        approval_deadline,
        approval_deadline
    ));
}

/// A grant and an offer that both list Mode 3, and a Mode 3 request under
/// them.
fn mode3_setup() -> (Grant, batonly_connector::policy::AgentOffer, TaskRequest) {
    let mut g = grant();
    g.agents[0].modes.push(Mode::AHostsExecution);
    let mut o = offer();
    o.modes.insert(Mode::AHostsExecution);
    o.mode3 = Some(card_sandbox());
    let mut r = request();
    r.mode = Mode::AHostsExecution;
    r.mode3 = Some(mode3_block());
    (g, o, r)
}

/// [`ctx`], for a pair B holds as own-device (`own_device`) or not.
fn ctx_own(
    offer: &batonly_connector::policy::AgentOffer,
    own_device: bool,
) -> AdmissionContext<'_> {
    AdmissionContext {
        own_device,
        ..ctx(offer)
    }
}

/// A Mode 3 context with `relay_stream` true, template ok, and the given
/// served flag and limits.
fn mode3_ctx(
    offer: &batonly_connector::policy::AgentOffer,
    own_device: bool,
    served: bool,
) -> AdmissionContext<'_> {
    AdmissionContext {
        own_device,
        mode3: Mode3Context {
            served,
            template_problem: None,
            relay_stream: true,
            open: 0,
            open_for_peer: 0,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(offer)
    }
}

fn rejection(a: &batonly_connector::policy::Admission) -> Option<TaskReason> {
    match &a.decision {
        Decision::Reject { reason, .. } => Some(*reason),
        _ => None,
    }
}

/// Review of #85, L4: Mode 3 is refused until it ships, even when the grant
/// and B's setup both list it. Step 4, second part (mode3.md § 6): for a
/// pair B does not hold as own-device the reason is
/// `mode3_not_own_device`; a pair B holds is still refused, as the mode is
/// not served yet (now at the end of admission, after all other checks).
#[test]
fn mode3_is_refused_even_when_granted_and_offered() {
    let (g, o, mut r) = mode3_setup();
    r.credential = None;
    // Not own-device: mode3_not_own_device.
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, false, false))),
        Some(TaskReason::Mode3NotOwnDevice)
    );
    // Own-device but served=false: caps_missing first (no credential for
    // mode 3), but with a credential the "not available yet" kicks in.
    let mut r2 = r.clone();
    r2.credential = Some(common::request().credential.unwrap());
    r2.caps = Some(common::request().caps.unwrap());
    r2.mode3 = Some(mode3_block());
    assert_eq!(
        rejection(&admit(Some(&g), &r2, &mode3_ctx(&o, true, false))),
        Some(TaskReason::ModeNotAllowed)
    );
}

/// The own-device rule sits after "the mode is allowed" and before
/// everything of the request that follows it: a mode the grant or B's
/// setup does not list is `mode_not_allowed` whoever asks, and a pair that
/// is not held is refused before the caps, the key and the concurrency
/// limit are looked at.
#[test]
fn mode3_own_device_rule_follows_the_mode_and_precedes_the_rest() {
    let (g, o, r) = mode3_setup();
    for own_device in [false, true] {
        // Not in the grant: mode_not_allowed (before own-device check).
        assert_eq!(
            rejection(&admit(
                Some(&grant()),
                &r,
                &mode3_ctx(&o, own_device, false)
            )),
            Some(TaskReason::ModeNotAllowed)
        );
        // Not offered by B's setup.
        assert_eq!(
            rejection(&admit(
                Some(&g),
                &r,
                &mode3_ctx(&offer(), own_device, false)
            )),
            Some(TaskReason::ModeNotAllowed)
        );
    }
    // Later steps would refuse it too: the own-device rule answers first.
    let mut bad = r.clone();
    bad.caps = None;
    bad.credential = None;
    bad.has_raw_parts = true;
    let full = AdmissionContext {
        open_tasks: 1_000,
        ..mode3_ctx(&o, false, false)
    };
    assert_eq!(
        rejection(&admit(Some(&g), &bad, &full)),
        Some(TaskReason::Mode3NotOwnDevice)
    );
    // An earlier step still decides first.
    let mut revoked = g.clone();
    revoked.status = GrantStatus::Revoked;
    assert_eq!(
        rejection(&admit(Some(&revoked), &r, &mode3_ctx(&o, false, false))),
        Some(TaskReason::GrantRevoked)
    );
}

/// The rule holds wherever a task is checked again: on B's approval, and
/// when a task that waited is about to start. A pair that stopped being
/// held in between does not get its Mode 3 task started.
#[test]
fn mode3_own_device_rule_is_checked_again_on_approval_and_after_a_wait() {
    let (g, o, r) = mode3_setup();
    let approved = resolve_pending_approval(
        Some(&g),
        &r,
        &mode3_ctx(&o, false, false),
        ApprovalOutcome::Approved,
        ts("2030-01-01T00:00:00Z"),
    );
    assert_eq!(rejection(&approved), Some(TaskReason::Mode3NotOwnDevice));
    for approved_by_b in [false, true] {
        let waited = recheck_after_wait(Some(&g), &r, &mode3_ctx(&o, false, false), approved_by_b);
        assert_eq!(rejection(&waited), Some(TaskReason::Mode3NotOwnDevice));
    }
}

/// The mark changes nothing in Modes 1 and 2: the same request is admitted
/// whether or not B holds the pair as own-device.
#[test]
fn own_device_changes_nothing_in_modes_1_and_2() {
    let g = grant();
    let o = offer();
    let mut mode1 = request();
    mode1.mode = Mode::BHosts;
    mode1.caps = None;
    mode1.credential = None;
    for r in [request(), mode1] {
        let held = admit(Some(&g), &r, &ctx_own(&o, true));
        let not_held = admit(Some(&g), &r, &ctx_own(&o, false));
        assert!(matches!(held.decision, Decision::Admit { .. }), "{held:?}");
        assert_eq!(held, not_held);
    }
}

/// Review of #85, L5: A's requested caps are range-checked, and a zero spend
/// cap does not meet Mode 2's requirement.
#[test]
fn requested_caps_are_range_checked() {
    let g = grant();
    for caps in [
        Caps {
            wall_clock_s: Some(0),
            ..request().caps.unwrap()
        },
        Caps {
            turns: Some(0),
            ..request().caps.unwrap()
        },
    ] {
        let mut r = request();
        r.caps = Some(caps);
        assert_eq!(
            check_request(&r),
            Err(FollowUpRejection {
                code: JSONRPC_INVALID_PARAMS,
                reason: None
            })
        );
        // Admission refuses it too, for a caller that skipped the check.
        let o = offer();
        assert!(admit(Some(&g), &r, &ctx(&o)).invalid_params.is_some());
        assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::CapsExceedGrant));
    }
    for zero in ["0", "0.000"] {
        let mut r = request();
        r.caps.as_mut().unwrap().spend_usd = Some(zero.parse().unwrap());
        assert_eq!(check_request(&r), Ok(()));
        assert_eq!(
            reason_of(Some(&g), &r),
            Some(TaskReason::CapsMissing),
            "{zero}"
        );
    }
    let mut r = request();
    r.caps.as_mut().unwrap().spend_usd = Some("0.000000000001".parse().unwrap());
    assert_eq!(reason_of(Some(&g), &r), None);
}

/// Review of #85, H1: `grant_revision` must be 1 to 2^53 − 1 (bad params
/// otherwise); admission still decides without panicking.
#[test]
fn grant_revision_is_bounded() {
    let g = grant();
    assert_eq!(check_request(&request()), Ok(()));
    for rev in [0, 9_007_199_254_740_992, 1 << 60, u64::MAX] {
        let mut r = request();
        r.grant_revision = rev;
        assert_eq!(
            check_request(&r).unwrap_err().code,
            JSONRPC_INVALID_PARAMS,
            "{rev}"
        );
        // admit runs the same check: -32602, and a rejection for a caller
        // that ignores invalid_params.
        let o = offer();
        let a = admit(Some(&g), &r, &ctx(&o));
        assert_eq!(
            a.invalid_params.map(|e| e.code),
            Some(JSONRPC_INVALID_PARAMS)
        );
        assert!(matches!(a.decision, Decision::Reject { .. }));
    }
    assert_eq!(
        admit(Some(&g), &request(), &ctx(&offer())).invalid_params,
        None
    );
    let mut r = request();
    r.grant_revision = 9_007_199_254_740_991;
    assert_eq!(check_request(&r), Ok(()));
    assert_eq!(reason_of(Some(&g), &r), Some(TaskReason::GrantUnknown));
}

/// #231: the connector's ceiling refuses a request over it for a new task
/// and lowers it for an admitted task or a new attempt of one; it never
/// raises a cap, and leaves a grant's own cap to admission.
#[test]
fn the_wall_clock_ceiling_refuses_or_clamps() {
    use batonly_connector::policy::{OverCeiling, WallClockClamp, apply_wall_clock_ceiling};
    let mut no_cap = grant();
    no_cap.caps.wall_clock_s = None;
    for a in &mut no_cap.agents {
        a.caps = None;
    }
    let admitted = |w: Option<u64>| Decision::Admit {
        effective_caps: Caps {
            spend_usd: None,
            wall_clock_s: w,
            turns: None,
        },
    };
    let wall = |d: &Decision| match d {
        Decision::Admit { effective_caps } => effective_caps.wall_clock_s,
        d => panic!("{d:?}"),
    };
    let run = |g: &Grant, w: Option<u64>, over: OverCeiling| {
        let mut d = admitted(w);
        let clamp = apply_wall_clock_ceiling(&mut d, Some(g), "research", Some(600), over);
        (d, clamp)
    };
    // Over the ceiling: refused for a new task, clamped otherwise.
    let (d, clamp) = run(&no_cap, Some(14_400), OverCeiling::Refuse);
    assert!(
        matches!(
            d,
            Decision::Reject {
                reason: TaskReason::CapsExceedGrant,
                ..
            }
        ),
        "{d:?}"
    );
    assert_eq!(clamp, None);
    let (d, clamp) = run(&no_cap, Some(14_400), OverCeiling::Clamp);
    assert_eq!(wall(&d), Some(600));
    assert_eq!(
        clamp,
        Some(WallClockClamp {
            from_s: 14_400,
            to_s: 600
        })
    );
    // At or under the ceiling, or none asked: no clamp, never raised.
    for over in [OverCeiling::Refuse, OverCeiling::Clamp] {
        for (asked, got) in [
            (Some(600), Some(600)),
            (Some(30), Some(30)),
            (None, Some(600)),
        ] {
            let (d, clamp) = run(&no_cap, asked, over);
            assert_eq!(wall(&d), got);
            assert_eq!(clamp, None);
        }
    }
    // A grant that sets a cap is held to it, not to the ceiling.
    let (d, clamp) = run(&grant(), Some(3600), OverCeiling::Clamp);
    assert_eq!(wall(&d), Some(3600));
    assert_eq!(clamp, None);
}

/// #449: a task that waited behind an earlier one in its context is
/// checked against the current grant before it starts, as at admission
/// (steps 1 to 6), but not against the concurrency limit (it counts
/// already), and of its Mode 2 key only the provider and format: the time
/// left is the wait's own rules' business, and a task without a key yet
/// asks for one.
#[test]
fn a_waited_task_is_checked_again_before_it_starts() {
    let o = offer();
    let full = AdmissionContext {
        now: now(),
        open_tasks: 1_000,
        offer: &o,
        own_device: false,
        mode3: Mode3Context::default(),
        starter: batonly_connector::starter::StarterContext::default(),
    };
    let check = |g: &Grant, r: &TaskRequest, approved: bool| match recheck_after_wait(
        Some(g),
        r,
        &full,
        approved,
    )
    .decision
    {
        Decision::Admit { .. } => None,
        Decision::NeedsApproval { .. } => Some(TaskReason::AwaitingProviderApproval),
        Decision::Reject { reason, .. } => Some(reason),
    };
    let g = grant();
    assert_eq!(check(&g, &request(), false), None);
    // A key about to run out, or none yet.
    let mut r = request();
    r.credential.as_mut().unwrap().expires_at = now().plus_seconds(60);
    assert_eq!(check(&g, &r, false), None);
    r.credential = None;
    assert_eq!(check(&g, &r, false), None);
    // A grant that no longer takes the key's provider or format.
    let mut narrowed = grant();
    narrowed.mode2.as_mut().unwrap().providers.clear();
    assert_eq!(
        check(&narrowed, &request(), false),
        Some(TaskReason::CredentialMissing)
    );
    let mut narrowed = grant();
    narrowed.mode2.as_mut().unwrap().formats.clear();
    assert_eq!(
        check(&narrowed, &request(), false),
        Some(TaskReason::CredentialMissing)
    );
    // Expired, the skill dropped, a lower cap.
    let mut expired = grant();
    expired.expires_at = Some(now());
    assert_eq!(
        check(&expired, &request(), false),
        Some(TaskReason::GrantExpired)
    );
    let mut dropped = grant();
    dropped.agents[0]
        .skills
        .insert("summarise".into(), SkillPolicy::Never);
    assert_eq!(
        check(&dropped, &request(), true),
        Some(TaskReason::SkillDenied)
    );
    let mut lower = grant();
    lower.agents[0].caps = Some(Caps {
        wall_clock_s: Some(600),
        ..Caps::default()
    });
    assert_eq!(
        check(&lower, &request(), false),
        Some(TaskReason::CapsExceedGrant)
    );
    // A skill now `ask`: to B unless B approved the task.
    let mut ask = grant();
    ask.agents[0]
        .skills
        .insert("summarise".into(), SkillPolicy::Ask);
    assert_eq!(
        check(&ask, &request(), false),
        Some(TaskReason::AwaitingProviderApproval)
    );
    assert_eq!(check(&ask, &request(), true), None);
}

// ---- Mode 3 admission: rule 4a mismatches ----

/// A fully valid Mode 3 request with `served=true` is admitted; with
/// `served=false` it gets `mode_not_allowed` at the end.
#[test]
fn mode3_valid_request_served_true_admits() {
    let (g, o, r) = mode3_setup();
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, true));
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
}

#[test]
fn mode3_valid_request_served_false_gets_not_available() {
    let (g, o, r) = mode3_setup();
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, false));
    assert_eq!(rejection(&a), Some(TaskReason::ModeNotAllowed));
    // Check the detail says "not available yet".
    if let Decision::Reject { detail, .. } = &a.decision {
        assert!(detail.contains("not available yet"), "{detail}");
    }
}

#[test]
fn mode3_ask_skill_served_true_needs_approval() {
    let (mut g, o, mut r) = mode3_setup();
    r.skill_id = Some("send-email".into());
    g.agents[0]
        .skills
        .insert("send-email".into(), SkillPolicy::Ask);
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, true));
    assert!(
        matches!(a.decision, Decision::NeedsApproval { .. }),
        "{a:?}"
    );
}

#[test]
fn mode3_missing_block_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    r.mode3 = None;
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

#[test]
fn mode3_null_block_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    r.mode3 = Some(Value::Null);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

#[test]
fn mode3_unknown_field_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    let mut block = mode3_block();
    block["mounts"] = json!([]);
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

#[test]
fn mode3_wrong_digest_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    let mut block = mode3_block();
    block["image"] = json!(
        "ghcr.io/batonly/mode3-base@sha256:0000000000000000000000000000000000000000000000000000000000000000"
    );
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

#[test]
fn mode3_platform_not_in_card_is_mismatch() {
    let (g, mut o, mut r) = mode3_setup();
    // Card only lists amd64, block says arm64.
    o.mode3.as_mut().unwrap().platforms = vec![Platform::LinuxAmd64];
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
    // Block says amd64 instead - should work.
    let mut block = mode3_block();
    block["platform"] = json!("linux/amd64");
    r.mode3 = Some(block);
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, true));
    assert!(
        !matches!(
            a.decision,
            Decision::Reject {
                reason: TaskReason::Mode3Mismatch,
                ..
            }
        ),
        "{a:?}"
    );
}

#[test]
fn mode3_resource_above_card_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    // vcpus above card's 4
    let mut block = mode3_block();
    block["resources"]["vcpus"] = json!(5);
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
    // memory_mib above card's 4096
    let mut block = mode3_block();
    block["resources"]["memory_mib"] = json!(4097);
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
    // disk_mib above card's 16384
    let mut block = mode3_block();
    block["resources"]["disk_mib"] = json!(16385);
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
    // At the card's value: ok.
    let mut block = mode3_block();
    block["resources"]["vcpus"] = json!(4);
    block["resources"]["memory_mib"] = json!(4096);
    block["resources"]["disk_mib"] = json!(16384);
    r.mode3 = Some(block);
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, true));
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
}

#[test]
fn mode3_resource_absent_in_card_accepts_core_only() {
    let (g, mut o, r) = mode3_setup();
    // Card has no resource limits: A's own setting decides, only core
    // minimums apply (which from_sidecar checks). Should admit.
    o.mode3.as_mut().unwrap().resources = CardResources::default();
    let a = admit(Some(&g), &r, &mode3_ctx(&o, true, true));
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
}

#[test]
fn mode3_egress_not_subset_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    let mut block = mode3_block();
    block["egress"] = json!(["api.github.com:443", "api.openai.com:443"]);
    r.mode3 = Some(block);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

#[test]
fn mode3_keep_s_too_large_is_mismatch() {
    let (g, o, mut r) = mode3_setup();
    let mut block = mode3_block();
    block["keep_s"] = json!(86401);
    r.mode3 = Some(block);
    // from_sidecar will catch this as Mode3Error::KeepS.
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
}

/// Own-device refusal comes before rule 4a: a bad block from a
/// non-own-device pair still gets `mode3_not_own_device`.
#[test]
fn mode3_own_device_before_block_check() {
    let (g, o, mut r) = mode3_setup();
    r.mode3 = Some(json!({"bad": true})); // bad block
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, false, true))),
        Some(TaskReason::Mode3NotOwnDevice)
    );
}

#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_template_problem_gives_mode_not_allowed() {
    let (g, o, r) = mode3_setup();
    let problem = "template changed since you approved it";
    let c = AdmissionContext {
        own_device: true,
        mode3: Mode3Context {
            served: true,
            template_problem: Some(problem),
            relay_stream: true,
            open: 0,
            open_for_peer: 0,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(&o)
    };
    let a = admit(Some(&g), &r, &c);
    assert_eq!(rejection(&a), Some(TaskReason::ModeNotAllowed));
    if let Decision::Reject { detail, .. } = &a.decision {
        // The fixed words only: the problem itself is never passed on.
        assert_eq!(detail, "mode 3 template check failed");
    }
}

/// A pair B does not hold as own-device gets `mode3_not_own_device`
/// whatever B's template or relay state is: nothing of B's setup is told
/// to it (task-lifecycle.md rule 4).
#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_own_device_comes_before_template_and_relay_state() {
    let (g, o, r) = mode3_setup();
    for (template_problem, relay_stream) in [
        (Some("template changed since you approved it"), true),
        (None, false),
        (Some("template changed since you approved it"), false),
    ] {
        let c = AdmissionContext {
            own_device: false,
            mode3: Mode3Context {
                served: true,
                template_problem,
                relay_stream,
                open: 0,
                open_for_peer: 0,
                max_concurrent: 2,
                max_per_peer: 1,
            },
            ..ctx(&o)
        };
        assert_eq!(
            rejection(&admit(Some(&g), &r, &c)),
            Some(TaskReason::Mode3NotOwnDevice)
        );
    }
}

#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_relay_stream_false_gives_mode_not_allowed() {
    let (g, o, r) = mode3_setup();
    let c = AdmissionContext {
        own_device: true,
        mode3: Mode3Context {
            served: true,
            template_problem: None,
            relay_stream: false,
            open: 0,
            open_for_peer: 0,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(&o)
    };
    let a = admit(Some(&g), &r, &c);
    assert_eq!(rejection(&a), Some(TaskReason::ModeNotAllowed));
    if let Decision::Reject { detail, .. } = &a.decision {
        assert!(detail.contains("stream"), "{detail}");
    }
}

// ---- Mode 3: rules 5 and 6 (caps and credential) ----

#[test]
fn mode3_spend_cap_absent_or_zero_is_caps_missing() {
    let (g, o, mut r) = mode3_setup();
    r.caps = None;
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::CapsMissing)
    );
    let mut r2 = r.clone();
    r2.caps = Some(Caps {
        spend_usd: Some("0".parse().unwrap()),
        wall_clock_s: Some(1800),
        turns: None,
    });
    assert_eq!(
        rejection(&admit(Some(&g), &r2, &mode3_ctx(&o, true, true))),
        Some(TaskReason::CapsMissing)
    );
}

#[test]
fn mode3_no_credential_is_credential_missing() {
    let (g, o, mut r) = mode3_setup();
    r.credential = None;
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::CredentialMissing)
    );
}

#[test]
fn mode3_provider_not_allowed_is_credential_missing() {
    let (mut g, o, r) = mode3_setup();
    g.mode2.as_mut().unwrap().providers.clear();
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::CredentialMissing)
    );
}

#[test]
fn mode3_credential_expiring_soon_is_credential_missing() {
    let (g, o, mut r) = mode3_setup();
    r.credential.as_mut().unwrap().expires_at = ts("2026-12-01T00:09:59Z");
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::CredentialMissing)
    );
}

// ---- Mode 3: rule 7 concurrency ----

#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_connector_wide_concurrency_limit() {
    let (g, o, r) = mode3_setup();
    let c = AdmissionContext {
        own_device: true,
        mode3: Mode3Context {
            served: true,
            template_problem: None,
            relay_stream: true,
            open: 2,
            open_for_peer: 0,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(&o)
    };
    let a = admit(Some(&g), &r, &c);
    assert_eq!(rejection(&a), Some(TaskReason::ConcurrencyLimit));
    if let Decision::Reject { detail, .. } = &a.decision {
        assert!(detail.contains("connector"), "{detail}");
    }
}

#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_per_peer_concurrency_limit() {
    let (g, o, r) = mode3_setup();
    let c = AdmissionContext {
        own_device: true,
        mode3: Mode3Context {
            served: true,
            template_problem: None,
            relay_stream: true,
            open: 0,
            open_for_peer: 1,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(&o)
    };
    let a = admit(Some(&g), &r, &c);
    assert_eq!(rejection(&a), Some(TaskReason::ConcurrencyLimit));
    if let Decision::Reject { detail, .. } = &a.decision {
        assert!(detail.contains("requester"), "{detail}");
    }
}

#[test]
#[allow(clippy::many_single_char_names)]
fn mode3_per_peer_counts_only_that_peer() {
    let (g, o, r) = mode3_setup();
    // open_for_peer=0 but open=1: should be admitted (per-peer is under).
    let c = AdmissionContext {
        own_device: true,
        mode3: Mode3Context {
            served: true,
            template_problem: None,
            relay_stream: true,
            open: 1,
            open_for_peer: 0,
            max_concurrent: 2,
            max_per_peer: 1,
        },
        ..ctx(&o)
    };
    let a = admit(Some(&g), &r, &c);
    assert!(matches!(a.decision, Decision::Admit { .. }), "{a:?}");
}

// ---------- 12e PR 3c: the grant's keep limit, Mode 3 skills ----------

/// Rule 4a: `keep_s` is also within the grant's `mode3.max_keep_s`, when
/// the grant sets one; a grant without the block has only the core limit.
#[test]
fn mode3_keep_s_is_within_the_grants_max_keep_s() {
    let (mut g, o, mut r) = mode3_setup();
    let keep = |r: &mut TaskRequest, s: u64| {
        let mut block = mode3_block();
        block["keep_s"] = json!(s);
        r.mode3 = Some(block);
    };
    // No block in the grant: up to the core limit.
    keep(&mut r, 86_400);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        None
    );
    g.mode3 = Some(batonly_core::grant::Mode3 { max_keep_s: 600 });
    for (s, ok) in [(0, true), (600, true), (601, false), (3600, false)] {
        keep(&mut r, s);
        assert_eq!(
            rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
            (!ok).then_some(TaskReason::Mode3Mismatch),
            "keep_s {s}"
        );
    }
    // `0` in the grant: no kept sandbox at all.
    g.mode3 = Some(batonly_core::grant::Mode3 { max_keep_s: 0 });
    keep(&mut r, 1);
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::Mode3Mismatch)
    );
    // A pair that is not own-device learns nothing of it.
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, false, true))),
        Some(TaskReason::Mode3NotOwnDevice)
    );
}

/// A skill runs where the card says: a Mode 3 task may name only a skill
/// of the Mode 3 template, and a Mode 1 or 2 task only one the shared
/// agent loads.
#[test]
fn a_mode3_task_names_only_a_template_skill() {
    let (g, mut o, mut r) = mode3_setup();
    // `summarise` is a chat skill only; `web-research` runs in both.
    o.mode3_skills = ["web-research".to_owned()].into_iter().collect();
    r.skill_id = Some("summarise".into());
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        Some(TaskReason::SkillUnknown)
    );
    r.skill_id = Some("web-research".into());
    assert_eq!(
        rejection(&admit(Some(&g), &r, &mode3_ctx(&o, true, true))),
        None
    );
    // A Mode 2 task is checked against the chat skills, as before.
    let mut m2 = request();
    m2.skill_id = Some("summarise".into());
    o.skills.remove("summarise");
    assert_eq!(
        rejection(&admit(Some(&g), &m2, &mode3_ctx(&o, true, true))),
        Some(TaskReason::SkillUnknown)
    );
    o.skills.insert("summarise".into());
    assert_eq!(
        rejection(&admit(Some(&g), &m2, &mode3_ctx(&o, true, true))),
        None
    );
}

/// For a Mode 3 task the mode and own-device checks come before the skill:
/// a pair B does not hold, and an agent with no Mode 3, get the same answer
/// whether the skill named is one of the template's or not.
#[test]
fn a_mode3_skill_answer_tells_nothing_before_the_own_device_check() {
    let (g, mut o, mut r) = mode3_setup();
    o.mode3_skills = ["web-research".to_owned()].into_iter().collect();
    for skill in ["web-research", "summarise", "no-such-skill", "shell"] {
        r.skill_id = Some(skill.into());
        assert_eq!(
            rejection(&admit(Some(&g), &r, &mode3_ctx(&o, false, true))),
            Some(TaskReason::Mode3NotOwnDevice),
            "{skill}"
        );
    }
    // An agent with no Mode 3 offer: `mode_not_allowed`, skill or not.
    let mut none = o.clone();
    none.modes.remove(&Mode::AHostsExecution);
    none.mode3 = None;
    none.mode3_skills.clear();
    for skill in [Some("web-research"), Some("no-such-skill"), None] {
        r.skill_id = skill.map(str::to_owned);
        assert_eq!(
            rejection(&admit(Some(&g), &r, &mode3_ctx(&none, true, true))),
            Some(TaskReason::ModeNotAllowed),
            "{skill:?}"
        );
    }
    // Modes 1 and 2 keep their order: the skill first.
    let mut m2 = request();
    m2.skill_id = Some("no-such-skill".into());
    let mut no2 = o.clone();
    no2.modes.remove(&Mode::APaysTokens);
    assert_ne!(
        rejection(&admit(Some(&g), &m2, &mode3_ctx(&no2, true, true))),
        Some(TaskReason::ModeNotAllowed)
    );
}

/// C19: the owner's switches, read for each card, reach friends already
/// admitted. The example grant names summarise and web-research `auto`,
/// send-email `ask`, shell `never`, default `never`.
fn owner(on: &[&str]) -> batonly_connector::owner_skills::OwnerView {
    let on: std::collections::BTreeSet<String> = on.iter().map(|s| (*s).to_owned()).collect();
    batonly_connector::owner_skills::OwnerView {
        on,
        something_else: None,
        ask_each_task: None,
        cards: None,
    }
}

fn with_owner(v: batonly_connector::owner_skills::OwnerView) -> AgentOffer {
    let mut o = offer();
    o.skills.insert("tone".into());
    o.owner = Some(Ok(v));
    o
}

fn decide(o: &AgentOffer, skill: Option<&str>) -> Decision {
    decide_owner(&grant(), o, skill)
}

fn decide_owner(g: &Grant, o: &AgentOffer, skill: Option<&str>) -> Decision {
    let mut r = request();
    r.skill_id = skill.map(str::to_owned);
    admit(Some(g), &r, &ctx(o)).decision
}

fn rejected(d: &Decision) -> Option<TaskReason> {
    match d {
        Decision::Reject { reason, .. } => Some(*reason),
        _ => None,
    }
}

#[test]
fn a_skill_switched_off_stops_the_next_card_of_an_admitted_friend() {
    // On: admitted as the grant says.
    let o = with_owner(owner(&["summarise"]));
    assert!(matches!(
        decide(&o, Some("summarise")),
        Decision::Admit { .. }
    ));
    // Off (the grant still names it `auto`): refused at the next card.
    let o = with_owner(owner(&[]));
    assert_eq!(
        rejected(&decide(&o, Some("summarise"))),
        Some(TaskReason::SkillDenied)
    );
    // A loaded skill switched off is still in the agent's prompt until the
    // next start: every card is refused until then (fails closed).
    let mut o = with_owner(owner(&["summarise"]));
    o.loaded.insert("tone".into());
    let mut v = owner(&["summarise"]);
    v.something_else = Some(true);
    let mut o2 = with_owner(v);
    o2.loaded.insert("tone".into());
    for (o, skill) in [(&o, Some("summarise")), (&o2, None)] {
        assert_eq!(
            rejected(&decide(o, skill)),
            Some(TaskReason::SkillDenied),
            "{skill:?}"
        );
    }
}

#[test]
fn a_skill_switched_on_applies_to_an_admitted_friend() {
    // `tone` is not in the grant: it gets the grant's default. A switch
    // never lowers what the grant asks for, and a loaded skill is in every
    // card's prompt, so the default reaches every card of that friend:
    // `never` refuses them all, `ask` makes each wait for B, `auto` runs.
    let mut o = with_owner(owner(&["summarise", "tone"]));
    o.loaded.insert("tone".into());
    for skill in [Some("tone"), Some("summarise")] {
        assert_eq!(
            rejected(&decide(&o, skill)),
            Some(TaskReason::SkillDenied),
            "{skill:?}"
        );
    }
    for (default, admitted) in [(SkillPolicy::Ask, false), (SkillPolicy::Auto, true)] {
        let mut g = grant();
        for a in &mut g.agents {
            a.default_skill_policy = default;
        }
        for skill in [Some("tone"), Some("summarise")] {
            let d = decide_owner(&g, &o, skill);
            if admitted {
                assert!(
                    matches!(d, Decision::Admit { .. }),
                    "{default:?} {skill:?}: {d:?}"
                );
            } else {
                assert!(
                    matches!(d, Decision::NeedsApproval { .. }),
                    "{default:?} {skill:?}: {d:?}"
                );
            }
        }
    }
    // A grant that names it `auto` runs it, loaded or not.
    let mut g = grant();
    for a in &mut g.agents {
        a.skills.insert("tone".into(), SkillPolicy::Auto);
    }
    assert!(matches!(
        decide_owner(&g, &o, Some("tone")),
        Decision::Admit { .. }
    ));
    assert!(matches!(
        decide_owner(&g, &o, Some("summarise")),
        Decision::Admit { .. }
    ));
    // The grant's own `never` for a skill stays, switched on or not.
    let o = with_owner(owner(&["shell"]));
    assert_eq!(
        rejected(&decide(&o, Some("shell"))),
        Some(TaskReason::SkillDenied)
    );
}

#[test]
fn something_else_and_ask_each_task_reach_admitted_friends() {
    let mut v = owner(&["summarise"]);
    v.something_else = Some(false);
    assert_eq!(
        rejected(&decide(&with_owner(v.clone()), None)),
        Some(TaskReason::PlainChatDenied)
    );
    v.something_else = Some(true);
    assert!(matches!(
        decide(&with_owner(v.clone()), None),
        Decision::Admit { .. }
    ));
    v.ask_each_task = Some(true);
    for skill in [None, Some("summarise")] {
        assert!(
            matches!(
                decide(&with_owner(v.clone()), skill),
                Decision::NeedsApproval { .. }
            ),
            "{skill:?}"
        );
    }
    let o = with_owner(v);
    let g = grant();
    assert!(skill_needs_approval(
        Some(&g),
        "research",
        Some("summarise"),
        Mode::APaysTokens,
        &o
    ));
}

#[test]
fn unreadable_switches_refuse() {
    let mut o = offer();
    o.owner = Some(Err("unreadable".into()));
    assert_eq!(
        rejected(&decide(&o, Some("summarise"))),
        Some(TaskReason::SkillDenied)
    );
    assert_eq!(rejected(&decide(&o, None)), Some(TaskReason::SkillDenied));
}
