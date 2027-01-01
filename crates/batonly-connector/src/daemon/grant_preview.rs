//! `grant.preview` (#387 PR G2, ui-contract.md § 5.5): what a `grant.issue`
//! of the same spec would do, coded, with nothing done.
//!
//! The issue and the preview share every check that needs no write and the
//! build of the unsigned grant ([`Shared::draft_issue`],
//! [`Shared::issue_peer_refusal`], [`Shared::starter_check`],
//! [`Shared::publish_refusal`]), so the preview cannot say yes to what the
//! issue refuses, or show another grant than the one it stores. The
//! preview then compares the built grant with the live revision
//! ([`super::grant_diff`]).
//!
//! **Side-effect free.** Nothing is signed, written, queued or sent, and no
//! event is emitted. It reads the stores, the peer files (re-read into
//! memory, as an issue does, when the peer is unknown or its key unusable)
//! and, for a grant with Mode 2, the Mode 2 model check, which may fetch
//! OpenRouter's lists (the proxy keeps them for a while). It takes no
//! `grant_ops`: a grant changed meanwhile is caught by the issue's #392
//! base guard, since the app sends the preview's `base_grant_id` and
//! `base_revision` with the issue.
//!
//! What the issue checks and the preview does not (they need a write or the
//! runtime's live state): a per-requester copy's grant policy hook (it
//! takes a requester row, which the issue mints), a copy the runtime could
//! not take in again at the last start (`create_failed`), the disk guard of
//! a copy to create (`disk_low`), the runtime's provisioning itself, and
//! the store's own guard (`superseded`, `stale_revision`) at the commit.

use std::collections::BTreeSet;

use batonly_core::a2a::TaskState;
use batonly_core::grant::{Grant, GrantStatus};
use batonly_core::types::{DeviceId, Mode, Uuid7};
use serde_json::{Map, Value, json};

use super::config::{self, GrantDraft, GrantSpec};
use super::{
    DaemonError, IssueStamp, Shared, base_mismatch, cmd_code, command_refusal, command_refusal_of,
    grant_diff, has_mode2, kept_starter_from_live, loaded_skill_policies, mode3_not_ready, peers,
    plain_chat_dropped,
};

/// The op's name.
pub(crate) const OP_PREVIEW: &str = "grant.preview";

/// Whether [`Shared::draft_issue`] checks the #392 base of the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BaseCheck {
    /// Always (the issue): a spec naming neither a base nor a new grant is
    /// refused.
    Always,
    /// Only when the spec names a base or a new grant (the preview): the
    /// app asks before it knows the base, and the preview tells it.
    IfNamed,
}

/// What an issue builds before it changes anything.
#[derive(Debug, Clone)]
pub(super) struct IssueDraft {
    /// The live revision it builds on (`None`: a new grant).
    pub(super) previous: Option<Grant>,
    /// The requester's current grant, stored but not readable (CN-10):
    /// the issue sets it aside before it publishes.
    pub(super) unreadable: Option<Uuid7>,
    /// The new revision, unsigned.
    pub(super) grant: Grant,
}

/// The spec of a `grant.issue` or `grant.preview` body (its `spec`
/// member; absent is `{}`), by the one parser both use.
///
/// # Errors
///
/// The refusal `bad_request`.
pub(super) fn parse_grant_spec(spec: Option<&Value>) -> Result<GrantSpec, Value> {
    serde_json::from_value::<GrantSpec>(spec.cloned().unwrap_or_else(|| json!({}))).map_err(|e| {
        command_refusal(
            cmd_code::BAD_REQUEST,
            format!("bad grant request: {e}"),
            json!({}),
        )
    })
}

/// A `grant.preview` (ui-contract.md § 5.5).
#[derive(Debug, Clone)]
pub(super) struct GrantPreview {
    /// The unsigned grant an issue would store (not in the answer: the
    /// app shows `changes`; tests compare it with what the issue stores).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) grant: Grant,
    /// The live revision it builds on.
    pub(super) base: Option<(Uuid7, u64)>,
    pub(super) diff: grant_diff::Diff,
    pub(super) restarts_runtime: bool,
    pub(super) affected_requesters: Vec<String>,
    pub(super) running_tasks: u64,
    /// Payer changes of per-requester copies (`{agent_id, from, to}`).
    pub(super) payer_switch: Vec<Value>,
    pub(super) starter_exposure: Option<config::StarterExposure>,
    /// `{code, params}` each.
    pub(super) warnings: Vec<Value>,
}

impl GrantPreview {
    /// The op's result (without `seq`): `{base_grant_id?, base_revision?,
    /// changes, widens, restarts_runtime, affected_requesters,
    /// running_tasks, payer_switch?, starter_exposure?, warnings}`.
    pub(super) fn to_value(&self) -> Value {
        let mut v = Map::new();
        if let Some((id, rev)) = &self.base {
            v.insert("base_grant_id".into(), json!(id));
            v.insert("base_revision".into(), json!(rev));
        }
        v.insert("changes".into(), json!(self.diff.changes));
        v.insert("widens".into(), json!(self.diff.widens));
        v.insert("restarts_runtime".into(), json!(self.restarts_runtime));
        v.insert(
            "affected_requesters".into(),
            json!(self.affected_requesters),
        );
        v.insert("running_tasks".into(), json!(self.running_tasks));
        if !self.payer_switch.is_empty() {
            v.insert("payer_switch".into(), json!(self.payer_switch));
        }
        if let Some(e) = &self.starter_exposure {
            v.insert("starter_exposure".into(), json!(e));
        }
        v.insert("warnings".into(), json!(self.warnings));
        Value::Object(v)
    }
}

/// A coded warning.
fn warning(code: &str, params: Value) -> Value {
    let mut v = Map::new();
    v.insert("code".into(), Value::from(code));
    v.insert("params".into(), params);
    Value::Object(v)
}

impl Shared {
    /// An issue's refusal of a peer whose pinned encryption key can't be
    /// used: `peer_key_unusable`, with [`Self::key_invalid_error`]'s words.
    pub(super) fn issue_key_invalid(&self, peer: &DeviceId) -> DaemonError {
        DaemonError::Refused {
            code: "peer_key_unusable",
            message: self.key_invalid_error(peer).to_string(),
        }
    }

    /// The issue's checks of the peer, reading only (the caller re-reads
    /// the peer files first when the peer is unknown or its key unusable):
    /// paired (`no_peer_named`), its key usable (`peer_key_unusable`), not
    /// being unpaired, and verified.
    pub(super) fn issue_peer_refusal(&self, peer: &DeviceId) -> Result<(), DaemonError> {
        match self.sealer.peer(peer) {
            None => Err(DaemonError::Refused {
                code: cmd_code::NO_PEER_NAMED,
                message: DaemonError::UnknownPeer(peer.clone()).to_string(),
            }),
            // Nothing could be sent to it, the grant included.
            Some(r) if r.enc_key_invalid() => Err(self.issue_key_invalid(peer)),
            Some(_) if peers::unpairing_pending(&self.sealer.wire, peer) => Err(DaemonError::Peer(
                peers::unpairing_refusal(&self.sealer.wire, peer),
            )),
            // The flag too: a failed check whose record could not be saved
            // is unverified whatever the reloaded record says.
            Some(_) if self.sealer.unverified(peer) => Err(DaemonError::Peer(format!(
                "{peer} is unverified (its safety code check failed or did not finish, or its device key changed); re-verify it with the other person first: `batonly pair verify {peer}` (`batonly pair confirm {peer}` after a key change)"
            ))),
            Some(_) => Ok(()),
        }
    }

    /// The issue's checks of `spec` against `current` (the requester's
    /// current grant, or the ID of one stored and unreadable) and the build
    /// of the unsigned revision, in the issue's order: the #392 base
    /// (`base`), the kept `starter`, the grant document (an unknown agent
    /// or skill, a mode not served, the starter asks), Mode 3 set up for
    /// every agent it names, and no plain-chat policy dropped. Reads only;
    /// a new grant's ID is minted here.
    ///
    /// # Errors
    ///
    /// The refusal, coded where it has a code (`starter_*`).
    pub(super) fn draft_issue(
        &self,
        peer: &DeviceId,
        spec: &GrantSpec,
        current: Result<Option<Grant>, Uuid7>,
        base: BaseCheck,
    ) -> Result<IssueDraft, DaemonError> {
        // A grant of this computer's earlier identity is no base (C17):
        // the issue ends it and starts a new grant.
        let (previous, unreadable) = match current {
            Ok(g) => (
                g.filter(|g| g.status == GrantStatus::Active && !self.of_old_identity(g)),
                None,
            ),
            Err(id) => (None, Some(id)),
        };
        // A re-issue B saw as a change to one revision of one grant, or a
        // new grant B asked for (#392): never applied over a grant B has
        // not seen.
        let named = spec.expect_new || spec.base_grant_id.is_some() || spec.base_revision.is_some();
        if (base == BaseCheck::Always || named)
            && let Some(why) = base_mismatch(spec, previous.as_ref(), unreadable.as_ref())
        {
            return Err(DaemonError::Grant(why));
        }
        // A kept `starter` is the one the live revision has, or it is
        // refused (the connector, not the client, decides what "kept"
        // means: never added, never on a new grant); the stored value is
        // what is kept.
        let spec = kept_starter_from_live(spec, previous.as_ref())?;
        let (grant_id, revision) = match &previous {
            Some(g) => (g.grant_id.clone(), g.revision + 1),
            None => (
                crate::ids::new_id()
                    .parse::<Uuid7>()
                    .map_err(|e| DaemonError::Grant(e.to_string()))?,
                1,
            ),
        };
        let draft = GrantDraft {
            agents: &self.agents,
            offered_modes: &self.offered_modes,
            provider: self.signing_device(),
            requester: peer.clone(),
            grant_id,
            revision,
            now: self.now(),
            starter_key_bound: self.orch.starter_bound(),
        };
        let grant = spec
            .to_grant_coded(&draft)
            .map_err(|(e, code)| match code {
                Some(code) => DaemonError::Starter { code, message: e.0 },
                None => DaemonError::Grant(e.0),
            })?;
        if let Some(why) = mode3_not_ready(&grant, &self.mode3_sandboxes) {
            return Err(DaemonError::Grant(why));
        }
        if let Some(why) = previous
            .as_ref()
            .and_then(|p| plain_chat_dropped(p, &grant))
        {
            return Err(DaemonError::Grant(why));
        }
        Ok(IssueDraft {
            previous,
            unreadable,
            grant,
        })
    }

    /// `grant.preview` of `spec` for `peer`: the issue's checks that need
    /// no write, in its order, and what the issue would change (module
    /// docs).
    ///
    /// # Errors
    ///
    /// What the issue would refuse with.
    pub(super) async fn preview_grant(
        &self,
        peer: &DeviceId,
        spec: &GrantSpec,
    ) -> Result<GrantPreview, DaemonError> {
        self.rotation_refuse_grant_change(peer)?;
        self.reload_peers_for(peer);
        self.issue_peer_refusal(peer)?;
        let now = IssueStamp {
            epoch: self.peer_epoch(peer),
            replay_from_ms: None,
        };
        if let Some(why) = self.issue_overtaken(peer, now)? {
            return Err(Self::superseded_error(why));
        }
        let current = self.current_grant(peer)?;
        let IssueDraft {
            previous, grant, ..
        } = self.draft_issue(peer, spec, current, BaseCheck::IfNamed)?;
        let mut warnings = Vec::new();
        if !self.holds_own_device(peer)
            && grant
                .agents
                .iter()
                .any(|a| a.modes.contains(&Mode::AHostsExecution))
        {
            warnings.push(warning("mode3_not_own_device", json!({})));
        }
        let starter = self.starter_check(previous.as_ref(), &grant)?;
        // As the issue: the model check matters only for a grant with
        // mode 2 (`admit_mode2_model`).
        let model_check = if has_mode2(&grant) {
            self.mode2_model_check().await
        } else {
            None
        };
        if let Some(e) = self.publish_refusal(peer, &grant, None, model_check)? {
            warnings.push(warning(e.code(), e.params()));
        }
        let payer_switch = match &self.copies {
            Some(c) => c.preview_payers(&grant)?,
            None => Vec::new(),
        };
        if let Some((total, budget)) = &starter.over_budget {
            warnings.push(warning(
                "starter_over_budget",
                json!({"per_person_usd": total, "daily_budget_usd": budget.to_string()}),
            ));
        }
        for p in loaded_skill_policies(&grant, self.skill_runs_in.as_ref()) {
            let id = p.agent.agent_id.as_str();
            if !p.never.is_empty() {
                warnings.push(warning(
                    "loaded_skill_never",
                    json!({"agent_id": id, "skills": p.never}),
                ));
            }
            if !p.ask.is_empty() {
                warnings.push(warning(
                    "loaded_skill_ask",
                    json!({"agent_id": id, "skills": p.ask}),
                ));
            }
        }
        // The runtime restarts only to add the peer to a shared runtime
        // (Hermes: a new token in the gateway's `.env`); a per-requester
        // copy is its requester's alone.
        let restarts_runtime = self
            .copies
            .as_ref()
            .is_none_or(|c| c.needs_shared_peer(&grant))
            && self.adapter.provision_restarts(peer);
        let (affected_requesters, running_tasks) = if restarts_runtime {
            self.shared_runtime_turns()?
        } else {
            (Vec::new(), 0)
        };
        Ok(GrantPreview {
            diff: grant_diff::diff(previous.as_ref(), &grant),
            base: previous.as_ref().map(|g| (g.grant_id.clone(), g.revision)),
            starter_exposure: config::starter_exposure(&grant, &self.orch.starter_budget_usd()),
            grant,
            restarts_runtime,
            affected_requesters,
            running_tasks,
            payer_switch,
            warnings,
        })
    }

    /// The tasks a restart of the shared runtime drops: the requesters
    /// (sorted, each once) and the number of tasks running (`WORKING`) on
    /// an agent the shared runtime serves (not a per-requester copy).
    fn shared_runtime_turns(&self) -> Result<(Vec<String>, u64), DaemonError> {
        let open = self
            .orch
            .store()
            .open_tasks()
            .map_err(crate::orchestrator::OrchestratorError::from)?;
        let mut who = BTreeSet::new();
        let mut n = 0_u64;
        for t in open.iter().filter(|t| {
            t.state == TaskState::Working
                && self
                    .copies
                    .as_ref()
                    .is_none_or(|c| !c.serves_agent(&t.agent_id))
        }) {
            who.insert(t.requester.to_string());
            n += 1;
        }
        Ok((who.into_iter().collect(), n))
    }

    /// The `grant.preview` op for `peer` and the body's `spec`: its result
    /// (without `seq`), or its refusal (without `id`).
    pub(crate) async fn grant_preview_answer(
        &self,
        peer: &DeviceId,
        spec: Option<&Value>,
    ) -> Result<Value, Value> {
        let spec = parse_grant_spec(spec)?;
        self.preview_grant(peer, &spec)
            .await
            .map(|p| p.to_value())
            .map_err(|e| command_refusal_of(&e))
    }
}

#[cfg(test)]
#[path = "grant_preview_tests.rs"]
mod tests;
