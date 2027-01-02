//! Inbound `a2a.request` handling: method dispatch, `SendMessage`
//! (new task, answer to `INPUT_REQUIRED`, resubmission), `GetTask`,
//! `ListTasks` and `CancelTask`.

use batonly_core::a2a::{
    A2A_VERSION, A2aRequest, JsonRpcResponse, ListTasksParams, Message, Part, SendMessageParams,
    TASK_EXTENSION, TaskIdParams, TaskSidecar, TaskState, codes,
};
use batonly_core::grant::{AgentGrant, Caps};
use batonly_core::protocol::TaskReason;
use batonly_core::types::{DeviceId, Mode, Timestamp, Usd};
use serde_json::{Value, json};
use std::sync::Arc;

use super::{Mode2Proxy, Orchestrator, OrchestratorError, Transition};
use crate::audit::AuditEvent;
use crate::blob::BlobRef;
use crate::cards;
use crate::ids::new_id;
use crate::outbox::{Outbound, OutboxMessage};
use crate::passthrough::{InputError, rebuild_for_runtime};
use crate::policy::{
    self, AdmissionContext, AgentOffer, CredentialInfo, Decision, MAX_INLINE_TEXT_BYTES,
    TaskRequest,
};
use crate::starter::StarterContext;
use crate::store::{
    Attachment, CredentialRef, RuntimeBinding, StarterLedger, StarterTask, StoreError, TaskRecord,
};

/// Methods A2A defines that the connector does not offer (`-32004`).
const UNSUPPORTED: &[&str] = &[
    "SendStreamingMessage",
    "SubscribeToTask",
    "CreateTaskPushNotificationConfig",
    "SetTaskPushNotificationConfig",
    "GetTaskPushNotificationConfig",
    "ListTaskPushNotificationConfig",
    "ListTaskPushNotificationConfigs",
    "DeleteTaskPushNotificationConfig",
    "GetExtendedAgentCard",
];

/// A JSON-RPC error answer, before the request ID is attached.
struct RpcError {
    code: i64,
    message: String,
    reason: Option<&'static str>,
}

/// The longest error message an answer carries, in bytes. A message can
/// quote what A sent (a parser's error text): it is cut there, so what an
/// answer echoes stays bounded (audit CN-09).
pub(crate) const MAX_ERROR_MESSAGE_BYTES: usize = 256;

/// `s` cut to at most `max` bytes, on a character boundary.
fn cut_to(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: cut_to(message.into(), MAX_ERROR_MESSAGE_BYTES),
            reason: None,
        }
    }

    fn reason(mut self, r: TaskReason) -> Self {
        self.reason = Some(r.as_str());
        self
    }

    fn not_found() -> Self {
        Self::new(codes::TASK_NOT_FOUND, "task not found")
    }

    fn internal(e: &dyn std::fmt::Display) -> Self {
        // Details stay on B's machine; A gets a generic fault.
        // The error may quote what a requester or the runtime sent.
        batonly_core::elog!(
            "batonly-connector: internal error: {}",
            batonly_core::log::untrusted(&e.to_string())
        );
        Self::fault()
    }

    /// [`Self::internal`] for an audit error, logged as it is: the only
    /// text in one that came from outside (a malformed record's) is
    /// escaped where the error is built.
    fn internal_audit(e: &crate::audit::AuditError) -> Self {
        batonly_core::elog!("batonly-connector: internal error: {e}");
        Self::fault()
    }

    fn fault() -> Self {
        Self::new(codes::INTERNAL_ERROR, "connector fault")
    }
}

impl From<StoreError> for RpcError {
    fn from(e: StoreError) -> Self {
        Self::internal(&e)
    }
}

impl From<OrchestratorError> for RpcError {
    fn from(e: OrchestratorError) -> Self {
        match &e {
            OrchestratorError::Audit(a) => Self::internal_audit(a),
            _ => Self::internal(&e),
        }
    }
}

impl From<crate::audit::AuditError> for RpcError {
    fn from(e: crate::audit::AuditError) -> Self {
        // Every audit failure is B's: A's values are checked at the edge
        // (jcs::check_integers), so Canonical and Serialize, like Locked,
        // Poisoned, I/O and verification failures, are a connector fault.
        // Details go to stderr; A sees a generic fault.
        Self::internal_audit(&e)
    }
}

type RpcResult = Result<Value, RpcError>;

/// The longest identifier from A that the connector may repeat back to it
/// (`messageId`, `contextId`, `taskId`, `referenceTaskIds`, the sidecar's
/// `agent_id`, `skill_id` and `resubmit_of`), in bytes.
pub(crate) const MAX_ID_BYTES: usize = 256;

/// The longest file name or media type of a part from A, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 255;

/// The most a message from A may hold besides its text and data parts'
/// content, as the connector stores it ([`stored_form`]): IDs, roles, file
/// names, media types and blob references (audit CN-09).
pub(crate) const MAX_STORED_OVERHEAD_BYTES: usize = 32 * 1024;

/// The most output modes A may list (`acceptedOutputModes`), each at most
/// [`MAX_NAME_BYTES`] long, as they are kept with the task (audit CN-09).
pub(crate) const MAX_OUTPUT_MODES: usize = 16;

/// `msg` as the connector keeps it (audit CN-09): the message's and its
/// parts' metadata, `extensions` and `referenceTaskIds` are dropped (B
/// never uses them, and they do not count towards the size limit), except
/// a file part's blob reference, which is kept in the form the connector
/// writes. What is left besides the content of its text, data and raw
/// parts must fit [`MAX_STORED_OVERHEAD_BYTES`], so what a requester can
/// make B keep per message is bounded. The content itself is bounded by
/// admission (a message over the inline limit, or with raw parts, is
/// rejected `input_too_large`), and a rejected message is kept without it
/// ([`without_content`]). The error names no value.
fn stored_form(mut msg: Message) -> Result<Message, RpcError> {
    msg.metadata = None;
    msg.extensions.clear();
    msg.reference_task_ids.clear();
    for p in &mut msg.parts {
        p.metadata = BlobRef::from_part(p).and_then(|r| r.to_part(None, None).metadata);
    }
    let mut shell = msg.clone();
    for p in &mut shell.parts {
        if p.text.is_some() {
            p.text = Some(String::new());
        }
        if p.data.is_some() {
            p.data = Some(Value::Null);
        }
        if p.raw.is_some() {
            p.raw = Some(String::new());
        }
    }
    let overhead = serde_json::to_vec(&shell).map_or(usize::MAX, |v| v.len());
    if overhead > MAX_STORED_OVERHEAD_BYTES {
        return Err(invalid(format!(
            "the message holds more than {MAX_STORED_OVERHEAD_BYTES} bytes besides the content of its parts (IDs, parts, file names, media types, file references)"
        )));
    }
    Ok(msg)
}

/// Blank the content of `messages`' parts (text, data, raw) when they are
/// kept for a task that is rejected and either did not come from the
/// grant's requester or is over the inline limit: such a task never runs,
/// and what B keeps of it stays bounded (audit CN-09). The parts, file
/// references and IDs stay, so the task still reads.
fn without_content(messages: &mut [Message]) {
    for m in messages {
        for p in &mut m.parts {
            if p.text.is_some() {
                p.text = Some(String::new());
            }
            if p.data.is_some() {
                p.data = Some(Value::Null);
            }
            if p.raw.is_some() {
                p.raw = Some(String::new());
            }
        }
    }
}

/// Whether a rejected task's message is kept without its content
/// ([`without_content`]).
fn keep_without_content(msg: &Message, from_requester: bool) -> bool {
    !from_requester || msg.inline_bytes() > MAX_INLINE_TEXT_BYTES || msg.has_raw_parts()
}

/// Refuse a message whose identifiers, file names or media types are
/// longer than the connector repeats back in its answers and events. The
/// error names the field, never its value.
fn check_echoed_sizes(msg: &Message, sc: Option<&TaskSidecar>) -> Result<(), RpcError> {
    let too_long = |field: &str, max: usize| invalid(format!("{field} is longer than {max} bytes"));
    let ids = [
        ("message.messageId", Some(msg.message_id.as_str())),
        ("message.contextId", msg.context_id.as_deref()),
        ("message.taskId", msg.task_id.as_deref()),
        ("task.agent_id", sc.and_then(|s| s.agent_id.as_deref())),
        ("task.skill_id", sc.and_then(|s| s.skill_id.as_deref())),
        (
            "task.resubmit_of",
            sc.and_then(|s| s.resubmit_of.as_deref()),
        ),
    ];
    for (field, v) in ids {
        if v.is_some_and(|v| v.len() > MAX_ID_BYTES) {
            return Err(too_long(field, MAX_ID_BYTES));
        }
    }
    if msg
        .reference_task_ids
        .iter()
        .any(|v| v.len() > MAX_ID_BYTES)
    {
        return Err(too_long("message.referenceTaskIds", MAX_ID_BYTES));
    }
    for (i, p) in msg.parts.iter().enumerate() {
        if p.filename
            .as_ref()
            .is_some_and(|v| v.len() > MAX_NAME_BYTES)
        {
            return Err(too_long(&format!("part {i} filename"), MAX_NAME_BYTES));
        }
        if p.media_type
            .as_ref()
            .is_some_and(|v| v.len() > MAX_NAME_BYTES)
        {
            return Err(too_long(&format!("part {i} mediaType"), MAX_NAME_BYTES));
        }
    }
    Ok(())
}

/// The most task JSON one `ListTasks` page carries (with one task always
/// listed), leaving room under the envelope limit for the response around
/// it.
pub(super) const LIST_PAGE_BYTES: usize = 200 * 1024;

/// Removes a blob's entry from [`Inner::blob_refreshes`] when dropped.
struct RefreshEntry {
    orch: Orchestrator,
    blob_id: String,
}

impl Drop for RefreshEntry {
    fn drop(&mut self) {
        self.orch
            .inner
            .blob_refreshes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.blob_id);
    }
}

/// The longest a `GetTask` waits for a blob to be uploaded again (#289).
const GET_TASK_REFRESH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The rejection status text for each admission reason.
fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(codes::INVALID_PARAMS, message)
}

impl Orchestrator {
    /// Handle one `a2a.request` from `sender` (the envelope's verified
    /// sender), carried in envelope `envelope_id`. The response is queued
    /// for the outbox (with `reply_to`), flushed, and returned. A
    /// `CancelTask` that cancels a task is answered when its stop is done,
    /// with the final event ([`Self::handle_request_detached`] does not
    /// wait for it).
    pub async fn handle_request(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        req: A2aRequest,
    ) -> JsonRpcResponse {
        self.handle_request_with(sender, envelope_id, req, true)
            .await
    }

    /// [`Self::handle_request`] for the daemon's inbox: a `CancelTask` that
    /// cancels a task returns as soon as the task is marked `CANCELED`
    /// (the fast part: the store commit, under the admission lock for a
    /// cancel by `messageId`), and the stop job it started sends the
    /// answer to A together with the final event and the truthful flags.
    /// What is returned for such a cancel is a placeholder with a null
    /// result: the answer is not this value.
    pub async fn handle_request_detached(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        req: A2aRequest,
    ) -> JsonRpcResponse {
        self.handle_request_with(sender, envelope_id, req, false)
            .await
    }

    async fn handle_request_with(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        req: A2aRequest,
        wait_stop: bool,
    ) -> JsonRpcResponse {
        // An `id` longer than an answer echoes is answered as null, here
        // and in the answer queued with a new task (audit CN-09).
        let mut req = req;
        if serde_json::to_vec(&req.rpc.id)
            .map_or(true, |v| v.len() > crate::outbox::MAX_ECHOED_ID_BYTES)
        {
            req.rpc.id = Value::Null;
        }
        let id = req.rpc.id.clone();
        // Boxed: admission and start make a large future.
        let result = Box::pin(self.dispatch(sender, envelope_id, req, wait_stop)).await;
        let (resp, queued) = match result {
            Ok((v, queued)) => (JsonRpcResponse::ok(id, v), queued),
            Err(e) => (JsonRpcResponse::err(id, e.code, e.message, e.reason), false),
        };
        if !queued {
            let m = OutboxMessage {
                id: new_id(),
                recipient: sender.clone(),
                reply_to: envelope_id.map(str::to_owned),
                payload: Outbound::Response { rpc: resp.clone() },
            };
            // If even this fails the store is broken; A retries by GetTask.
            let _ = self.inner.store.enqueue(self.now(), &[m]);
        }
        self.flush().await;
        resp
    }

    /// Returns the result, and whether the response was already queued with
    /// the change it reports.
    async fn dispatch(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        req: A2aRequest,
        wait_stop: bool,
    ) -> Result<(Value, bool), RpcError> {
        if req.a2a_version != A2A_VERSION {
            return Err(RpcError::new(
                codes::VERSION_NOT_SUPPORTED,
                "only A2A 1.0 is supported",
            ));
        }
        if !req.extensions.iter().any(|e| e == TASK_EXTENSION) {
            return Err(RpcError::new(
                codes::EXTENSION_SUPPORT_REQUIRED,
                format!("the {TASK_EXTENSION} extension is required"),
            ));
        }
        if req.rpc.jsonrpc != "2.0" {
            return Err(RpcError::new(codes::INVALID_REQUEST, "jsonrpc must be 2.0"));
        }
        let params = req.rpc.params;
        match req.rpc.method.as_str() {
            "SendMessage" => {
                let p: SendMessageParams = serde_json::from_value(params)
                    .map_err(|e| invalid(format!("bad SendMessage params: {e}")))?;
                let rpc_id = req.rpc.id;
                Box::pin(self.send_message(sender, envelope_id, &rpc_id, p, req.task)).await
            }
            "GetTask" => {
                let p: TaskIdParams = serde_json::from_value(params)
                    .map_err(|e| invalid(format!("bad GetTask params: {e}")))?;
                self.get_task(sender, &p).await.map(|v| (v, false))
            }
            "ListTasks" => {
                let p: ListTasksParams = serde_json::from_value(params)
                    .map_err(|e| invalid(format!("bad ListTasks params: {e}")))?;
                self.list_tasks(sender, &p).map(|v| (v, false))
            }
            "CancelTask" => {
                let p: TaskIdParams = serde_json::from_value(params)
                    .map_err(|e| invalid(format!("bad CancelTask params: {e}")))?;
                let rpc_id = req.rpc.id;
                self.cancel_by_requester(sender, envelope_id, rpc_id, &p, wait_stop)
                    .await
            }
            m if UNSUPPORTED.contains(&m) => Err(RpcError::new(
                codes::UNSUPPORTED_OPERATION,
                format!("{m} is not supported; B pushes every task event"),
            )),
            _ => Err(RpcError::new(codes::METHOD_NOT_FOUND, "unknown method")),
        }
    }

    /// Each blob part of `parts` with its refreshed reference, where the
    /// refresh ends by `deadline`.
    async fn refresh_parts(&self, parts: &mut [Part], deadline: tokio::time::Instant) {
        for part in parts {
            if let Some(r) = BlobRef::from_part(part)
                && let Some(fresh) = self.refreshed_blob(&r, deadline).await
                && fresh != r
            {
                *part = fresh.to_part(part.filename.take(), part.media_type.take());
            }
        }
    }

    /// The blob's reference to send now: the refreshed one if the refresh
    /// (one per blob at a time, run in its own task) ends within
    /// [`GET_TASK_REFRESH_WAIT`], else `None` (the stored one is sent).
    async fn refreshed_blob(&self, r: &BlobRef, deadline: tokio::time::Instant) -> Option<BlobRef> {
        use futures_util::FutureExt as _;
        let shared = {
            let mut m = self
                .inner
                .blob_refreshes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            m.entry(r.id.clone())
                .or_insert_with(|| {
                    let (me, blob) = (self.clone(), r.clone());
                    let job = tokio::spawn(async move {
                        // Removed however the refresh ends, a panic too.
                        let _entry = RefreshEntry {
                            orch: me.clone(),
                            blob_id: blob.id.clone(),
                        };
                        me.inner.blobs.refresh(&blob).await.ok()
                    });
                    async move { job.await.ok().flatten() }.boxed().shared()
                })
                .clone()
        };
        tokio::time::timeout_at(deadline, shared)
            .await
            .ok()
            .flatten()
    }

    fn own_task(&self, sender: &DeviceId, task_id: &str) -> Result<TaskRecord, RpcError> {
        match self.inner.store.task(task_id)? {
            Some(t) if &t.requester == sender => Ok(t),
            _ => Err(RpcError::not_found()),
        }
    }

    fn task_value(t: &TaskRecord) -> Value {
        json!({ "task": Self::to_task(t) })
    }

    async fn get_task(&self, sender: &DeviceId, p: &TaskIdParams) -> RpcResult {
        let t = self.own_task(sender, &p.id)?;
        let mut task = Self::to_task(&t);
        // Blobs may have expired at the relay; the blob side re-uploads.
        // The answer is the store's, plus a refresh that finishes within
        // [`GET_TASK_REFRESH_WAIT`]: a slower upload (shared by every poll
        // of that blob, and continuing without them) is in the next
        // answer, so a poll never holds a loop for the length of an upload
        // (#289).
        // One deadline for the whole answer, not one per blob.
        let deadline = tokio::time::Instant::now() + GET_TASK_REFRESH_WAIT;
        for a in &mut task.artifacts {
            self.refresh_parts(&mut a.parts, deadline).await;
        }
        // The agent's question to A (`INPUT_REQUIRED`) carries blobs too
        // when it is long, and waits for A's answer for longer than a
        // blob lives at the relay (#339).
        if let Some(m) = task.status.message.as_mut() {
            self.refresh_parts(&mut m.parts, deadline).await;
        }
        // The answer fits one envelope, whatever an earlier version stored
        // (connector-NEW-2): parts that do not are left out, and A is told.
        crate::passthrough::fit_task(&mut task);
        Ok(serde_json::to_value(task).unwrap_or(Value::Null))
    }

    /// One page of A's tasks, newest first: at most `pageSize` (100), and
    /// no more than [`LIST_PAGE_BYTES`] of tasks as JSON (always at least
    /// one), so a page fits an envelope. `nextPageToken` (the last task's
    /// ID) continues the listing; it is empty on the last page.
    fn list_tasks(&self, sender: &DeviceId, p: &ListTasksParams) -> RpcResult {
        let limit = p.page_size.unwrap_or(100).clamp(1, 100);
        let after = p.page_token.as_deref().filter(|t| !t.is_empty());
        // One more than the page, to know whether another page follows.
        let records = self.inner.store.list_tasks_after(
            sender,
            p.context_id.as_deref(),
            p.status,
            after,
            limit + 1,
        )?;
        let mut tasks = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for (i, r) in records.iter().enumerate() {
            // Each task fits an envelope, as `GetTask` answers it.
            let mut t = Self::to_task(r);
            crate::passthrough::fit_task(&mut t);
            let task = serde_json::to_value(t).map_err(|e| RpcError::internal(&e))?;
            let size = serde_json::to_vec(&task).map_or(0, |v| v.len());
            let full = i >= usize::try_from(limit).unwrap_or(100)
                || (!tasks.is_empty() && bytes + size > LIST_PAGE_BYTES);
            if full {
                more = true;
                break;
            }
            bytes += size;
            tasks.push(task);
        }
        let n = tasks.len();
        let next = if more {
            records[n - 1].task_id.clone()
        } else {
            String::new()
        };
        Ok(json!({
            "tasks": tasks,
            "nextPageToken": next,
            "pageSize": n,
            "totalSize": n,
        }))
    }

    /// A's `CancelTask`. The fast part is a store commit and nothing slow:
    /// the task is found and marked `CANCELED` (`cancel_pending`, with A's
    /// request kept in the mark). For a cancel by `messageId` the lookup,
    /// the mark and, when no task exists yet, the cancel mark
    /// ([`CancelMarks`]) are one section under the admission lock with no
    /// await in it, so admission of that `SendMessage` either inserted
    /// first (found here) or sees the mark (stored already `CANCELED`);
    /// nothing waits for it to arrive. The stop is a job
    /// ([`Self::spawn_stop`]); its commit sends A the answer together with
    /// the final event. A cancel answered early would lose the flags:
    /// A ignores them once its view is terminal.
    async fn cancel_by_requester(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        rpc_id: Value,
        p: &TaskIdParams,
        wait_stop: bool,
    ) -> Result<(Value, bool), RpcError> {
        let answer = crate::store::CancelAnswer {
            rpc_id,
            reply_to: envelope_id.map(str::to_owned),
        };
        let begun = if p.by_message_id() {
            let _admission = self.inner.admission.lock().await;
            let Some(t) = self.inner.store.task_by_message(sender, &p.id)? else {
                // The SendMessage has not been admitted: remembered, a
                // `messageId` longer than any SendMessage may carry never
                // is (audit CN-09).
                if p.id.len() <= MAX_ID_BYTES {
                    self.remember_cancel(sender, &p.id);
                }
                return Err(RpcError::not_found());
            };
            self.begin_requester_cancel(&t, &answer)?
        } else {
            let t = self.own_task(sender, &p.id)?;
            self.begin_requester_cancel(&t, &answer)?
        };
        let (claim, t) = begun;
        let job = self.spawn_stop(claim, t);
        if !wait_stop {
            return Ok((Value::Null, true));
        }
        match job.await {
            Ok(Ok(Some(t))) => Ok((
                serde_json::to_value(Self::to_task(&t)).unwrap_or(Value::Null),
                true,
            )),
            Ok(Ok(None)) => Err(RpcError::new(
                codes::TASK_NOT_CANCELABLE,
                "task already ended",
            )),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(RpcError::new(
                codes::INTERNAL_ERROR,
                "the stop of the task failed; it is canceled",
            )),
        }
    }

    /// The fast part for one task: refused if it ended, else marked
    /// `CANCELED` with A's request kept, and the stop job's claim taken
    /// before the mark so the tick never sees a marked task with no job.
    fn begin_requester_cancel(
        &self,
        t: &TaskRecord,
        answer: &crate::store::CancelAnswer,
    ) -> Result<(super::control::StopClaim, TaskRecord), RpcError> {
        if t.state.is_terminal() {
            return Err(RpcError::new(
                codes::TASK_NOT_CANCELABLE,
                format!("task is already {}", t.state.as_str()),
            ));
        }
        let ended = || RpcError::new(codes::TASK_NOT_CANCELABLE, "task already ended");
        let claim = self.claim_stop(&t.task_id).ok_or_else(ended)?;
        let marked = self
            .mark_canceled_answering(&t.task_id, TaskReason::CanceledByRequester, Some(answer))?
            .ok_or_else(ended)?;
        Ok((claim, marked))
    }

    async fn send_message(
        &self,
        sender: &DeviceId,
        envelope_id: Option<&str>,
        rpc_id: &Value,
        p: SendMessageParams,
        sidecar: Option<TaskSidecar>,
    ) -> Result<(Value, bool), RpcError> {
        check_echoed_sizes(&p.message, sidecar.as_ref())?;
        // Not stored; the card checks read them (C18).
        let reference_task_ids = p.message.reference_task_ids.clone();
        let msg = stored_form(p.message)?;
        if let Some(existing) = self.inner.store.task_by_message(sender, &msg.message_id)? {
            return Ok((Self::task_value(&existing), false));
        }
        if let Some(task_id) = msg.task_id.clone() {
            return Box::pin(self.follow_up(sender, &task_id, msg))
                .await
                .map(|v| (v, false));
        }
        let Some(sc) = sidecar else {
            return Err(invalid("SendMessage for a new task needs the task sidecar"));
        };
        // Values that cannot be signed, hashed or audited are refused at the
        // edge, before anything is decided or recorded.
        let raw = serde_json::to_value(&sc).map_err(|e| RpcError::internal(&e))?;
        if let Err(e) = batonly_core::jcs::check_integers(&raw) {
            return Err(invalid(format!("task sidecar: {e}")));
        }
        if msg.context_id.is_none() {
            return Err(invalid("message.contextId is required"));
        }
        // Parts the connector never passes on are bad params, not tasks.
        match rebuild_for_runtime(&msg, "", String::new()) {
            Ok(_) | Err(InputError::Raw(_)) => {}
            // C18: a card's first pass without a note has no part of its
            // own; the connector builds its words.
            Err(InputError::NoText) if sc.card.as_ref().is_some_and(|c| c.gaps.is_some()) => {}
            Err(e) => return Err(invalid(e.to_string())),
        }
        let modes = p
            .configuration
            .map(|c| c.accepted_output_modes)
            .unwrap_or_default();
        if modes.len() > MAX_OUTPUT_MODES || modes.iter().any(|m| m.len() > MAX_NAME_BYTES) {
            return Err(invalid(format!(
                "acceptedOutputModes takes at most {MAX_OUTPUT_MODES} modes of at most {MAX_NAME_BYTES} bytes each"
            )));
        }
        let new = NewTask {
            reference_task_ids,
            sender,
            envelope_id,
            rpc_id,
            msg,
            modes,
        };
        if let Some(old) = sc.resubmit_of.clone() {
            // A resubmission takes its card from the task it resubmits
            // (card.md § Passing a card).
            if sc.card.is_some() {
                return Err(invalid("a resubmission carries no card"));
            }
            return Box::pin(self.resubmission(new, &old, sc)).await;
        }
        let (Some(grant_id), Some(grant_revision), Some(agent_id), Some(mode)) =
            (sc.grant_id, sc.grant_revision, sc.agent_id, sc.mode)
        else {
            return Err(invalid(
                "task sidecar needs grant_id, grant_revision, agent_id and mode",
            ));
        };
        let spec = TaskSpec {
            grant_id,
            grant_revision,
            agent_id,
            skill_id: sc.skill_id,
            mode,
            caps: sc.caps,
            credential: sc.credential,
            attempt: 1,
            resubmit_of: None,
            started_at: None,
            mode3: sc.mode3,
            card: sc.card,
            card_id: None,
            version: None,
        };
        match self.admit_new(&new, spec).await? {
            Some(v) => Ok((v, true)),
            None => Err(RpcError::internal(&"a first attempt was declined")),
        }
    }

    /// Admission and creation of a new task (first attempt or
    /// resubmission). The response is committed with the task. A
    /// resubmission is inserted in one transaction with the old task's link
    /// (under the admission lock), and only if the old task is still
    /// resubmittable: `None` when it no longer was (the connector's own
    /// resubmission got there first), with nothing stored.
    async fn admit_new(
        &self,
        new: &NewTask<'_>,
        spec: TaskSpec,
    ) -> Result<Option<Value>, RpcError> {
        match self.admit_new_once(new, spec.clone(), false).await? {
            Admitted::Done(v) => Ok(v),
            // The ledger's own recheck refused a starter admission (a race
            // the admission lock did not cover: an unpair, or a day that
            // moved). Nothing was stored. A is answered with a REJECTED
            // task, `starter_unavailable`, by running admission again with
            // the starter side unavailable (12Q-A-07): never an internal
            // error, which invites a blind retry, and the audit shows both
            // lines.
            Admitted::LedgerRefused => match self.admit_new_once(new, spec, true).await? {
                Admitted::Done(v) => Ok(v),
                Admitted::LedgerRefused => {
                    Err(RpcError::internal(&"starter tasks are not available now"))
                }
            },
        }
    }

    /// One admission. With `deny_starter` the starter side counts as not
    /// configured, so a starter candidate is `starter_unavailable`.
    #[allow(clippy::too_many_lines)] // one linear admission sequence
    async fn admit_new_once(
        &self,
        new: &NewTask<'_>,
        spec: TaskSpec,
        deny_starter: bool,
    ) -> Result<Admitted, RpcError> {
        let now = self.now();
        let store = &self.inner.store;
        let request = TaskRequest {
            sender: new.sender.clone(),
            grant_id: spec.grant_id.clone(),
            grant_revision: spec.grant_revision,
            agent_id: spec.agent_id.clone(),
            skill_id: spec.skill_id.clone(),
            mode: spec.mode,
            caps: spec.caps.clone(),
            credential: spec.credential.as_ref().map(|c| CredentialInfo {
                provider: c.provider,
                format: c.format,
                expires_at: c.expires_at,
            }),
            inline_text_bytes: new.msg.inline_bytes(),
            has_raw_parts: new.msg.has_raw_parts(),
            has_tag_chars: new.msg.has_tag_chars(),
            mode3: spec.mode3.clone(),
        };
        // Held until the task is committed, so a revocation or grant change
        // cannot slip between the grant read and the insert.
        let admission_guard = self.inner.admission.lock().await;
        let grant = store.grant(&spec.grant_id)?;
        let open_tasks = store.open_tasks_for_grant(&spec.grant_id)?;
        let open = open_tasks.len() as u64;
        let offer = &self.offer_for(&spec.agent_id, grant.as_ref());
        // No task is left out here: a resubmission's predecessor is
        // terminal, and its sandbox holds its slot until it is gone.
        let mode3_ctx = self.mode3_context(request.mode, &spec.agent_id, new.sender, None);
        let (starter_ctx, starter_used) =
            self.starter_context(grant.as_ref(), &request, now, deny_starter)?;
        let mut admission = policy::admit(
            grant.as_ref(),
            &request,
            &AdmissionContext {
                now,
                open_tasks: open,
                offer,
                own_device: self.holds_own_device(new.sender),
                mode3: mode3_ctx,
                starter: starter_ctx,
            },
        );
        // C18: on an agent offered as cards, card.md's rules 2 to 8, after
        // the skill rule and before the mode: a refusal admission gave from
        // a later step gives way to the card's. A resubmission takes its
        // card from the task it resubmits.
        // B's own stops (a key change, a pause) are answered as they are,
        // before any card rule (task-lifecycle.md § Admission).
        let mut card = CardOutcome::default();
        let cards_apply = admission.invalid_params.is_none()
            && admission.evaluated_revision.is_some()
            && !refused_before_cards(&admission.decision)
            && !self.rotation_stopped()
            && self.sharing_paused().is_none();
        if cards_apply && offer.cards().is_none() && spec.card.is_some() {
            // A `card` to an agent that is not offered as cards: only a
            // change is let through, and it takes Version 1 as its card
            // (card.md § Passing a card); any other card is refused as
            // before.
            match self.card_check(new, &spec, offer)? {
                Ok(c) => card = c,
                Err(cards::Refusal::InvalidParams { reason, .. }) => {
                    admission.invalid_params = Some(policy::FollowUpRejection {
                        code: batonly_core::protocol::JSONRPC_INVALID_PARAMS,
                        reason,
                    });
                }
                Err(cards::Refusal::Reject {
                    reason,
                    detail,
                    send_cards,
                }) => {
                    admission.decision = Decision::Reject {
                        reason,
                        detail: detail.into(),
                    };
                    card.send_cards = send_cards;
                }
            }
        } else if cards_apply
            && spec.resubmit_of.is_some()
            && spec.card_id.is_none()
            && offer.cards().is_some()
        {
            // A's resubmission of a task from before the agent was offered
            // as cards would carry free text under a card: refused as a
            // pass without a card is (rule 2).
            admission.decision = Decision::Reject {
                reason: TaskReason::CardNeeded,
                detail: "this skill is a card now: pass it again".into(),
            };
        } else if cards_apply && spec.resubmit_of.is_none() && offer.cards().is_some() {
            match self.card_check(new, &spec, offer)? {
                Ok(c) => card = c,
                Err(cards::Refusal::InvalidParams { reason, .. }) => {
                    admission.invalid_params = Some(policy::FollowUpRejection {
                        code: batonly_core::protocol::JSONRPC_INVALID_PARAMS,
                        reason,
                    });
                }
                Err(cards::Refusal::Reject {
                    reason,
                    detail,
                    send_cards,
                }) => {
                    admission.decision = Decision::Reject {
                        reason,
                        detail: detail.into(),
                    };
                    card.send_cards = send_cards;
                }
            }
        }
        // B is changing its own device key (#279): nothing new is admitted,
        // whatever the grant allows (the check and the stop are the same
        // flag the start sets before any payload is replayed).
        if self.rotation_stopped() && !matches!(admission.decision, Decision::Reject { .. }) {
            admission.decision = Decision::Reject {
                reason: TaskReason::ProviderRotating,
                detail: "B is changing its device key for now; try again once B has finished"
                    .into(),
            };
        }
        // B paused sharing (#389): refused whatever the grant allows. A
        // sender with no usable grant keeps hearing about the grant.
        if self.sharing_paused().is_some() && !matches!(admission.decision, Decision::Reject { .. })
        {
            admission.decision = Decision::Reject {
                reason: TaskReason::SharingPaused,
                detail: "B has paused sharing for now; try again once B resumes".into(),
            };
        }
        // The pair is unverified (a failed or unfinished safety code check,
        // or a rotated device key not yet re-verified): no new task, whatever
        // the grant allows, until a re-verification matches.
        // The device's pinned encryption key can't be used (a pin an
        // earlier build stored): no answer could be sealed to it, so no new
        // task either. The refusal is recorded (task and audit) but can't
        // reach A; it is logged for B.
        match self.peer_refusal(new.sender) {
            Some(TaskReason::PeerKeyUnusable) => {
                batonly_core::elog!(
                    "batonly-connector: refused a task from {}: its encryption key can't be used, so nothing can be sent to it (peer_key_unusable); it needs pairing again",
                    new.sender
                );
                admission.decision = Decision::Reject {
                    reason: TaskReason::PeerKeyUnusable,
                    detail: "B's connector can't send anything to this device (its encryption key can't be used); pair again".into(),
                };
            }
            Some(_) => {
                admission.decision = Decision::Reject {
                    reason: TaskReason::PeerUnverified,
                    detail: "B's connector accepts no new tasks from this device until the pair is re-verified with both users present".into(),
                };
            }
            None => {}
        }
        // A new task's cap is A's choice: one over the ceiling is refused.
        // A resubmission's is what the connector gave the task, perhaps
        // under a higher ceiling: lowered to the current one (#231).
        let over_ceiling = if spec.resubmit_of.is_some() {
            policy::OverCeiling::Clamp
        } else {
            policy::OverCeiling::Refuse
        };
        let clamp = self.apply_wall_clock_ceiling(
            &mut admission.decision,
            grant.as_ref(),
            &spec.agent_id,
            offer,
            over_ceiling,
        );
        let out_of_time = self.refuse_if_no_time_left(&mut admission.decision, spec.started_at);
        // Files: count and size against the Agent Card limits, before any
        // blob is fetched.
        let turns_cap = match &admission.decision {
            Decision::Admit { effective_caps } | Decision::NeedsApproval { effective_caps, .. } => {
                effective_caps.turns
            }
            Decision::Reject { .. } => None,
        };
        if !matches!(admission.decision, Decision::Reject { .. })
            && let Err(detail) = self
                .check_runtime_text(&new.msg)
                .and_then(|()| self.check_files(&new.msg, turns_cap))
        {
            admission.decision = Decision::Reject {
                reason: TaskReason::InputTooLarge,
                detail,
            };
        }
        // A key B's proxy cannot serve (provider, format, base URL) is no
        // usable key.
        if !matches!(admission.decision, Decision::Reject { .. })
            && matches!(spec.mode, Mode::APaysTokens | Mode::AHostsExecution)
            && spec
                .credential
                .as_ref()
                .is_some_and(|c| !self.inner.proxy.accepts(c))
        {
            admission.decision = Decision::Reject {
                reason: TaskReason::CredentialMissing,
                detail: "B's Mode 2 proxy does not serve this provider".into(),
            };
        }
        // A per-requester agent's task (#425): the policy hook after rule
        // 1, and A's context ID kept out of the connector's own keys.
        if !matches!(admission.decision, Decision::Reject { .. })
            && let Some(g) = self.copy_gate()
            && g.serves(&spec.agent_id, spec.mode)
        {
            if new
                .msg
                .context_id
                .as_deref()
                .is_some_and(super::reserved_context_id)
            {
                return Err(invalid("message.contextId has a control character"));
            } else if let Some(gr) = grant.as_ref()
                && let Err(reason) =
                    g.check_task(gr, &spec.agent_id, spec.skill_id.as_deref(), spec.mode)
            {
                admission.decision = Decision::Reject {
                    reason,
                    detail: "B's connector does not take this task".into(),
                };
            }
        }
        let task_id = new_id();
        // Bad params first: no task, no audit record.
        if let Some(bad) = &admission.invalid_params {
            let mut e = RpcError::new(bad.code, "invalid task sidecar");
            e.reason = bad.reason.map(TaskReason::as_str);
            return Err(e);
        }
        // C18, rule 4: the friend's current Agent Card goes before the
        // refusal, so the page shows the sentence as it is now.
        // Only while the refusal is still the card's own (a refused pair
        // gets nothing of the cards).
        if card.send_cards
            && matches!(
                admission.decision,
                Decision::Reject {
                    reason: TaskReason::CardGaps,
                    ..
                }
            )
            && self.peer_refusal(new.sender).is_none()
            && let Some(h) = self.cards_hook()
        {
            h.send_cards(new.sender, new.envelope_id);
        }
        // Logs are per grant; a grant ID B never issued gets no log file.
        // A grant's log records what its requester asked for: a request
        // from any other device is answered and leaves no record there
        // (audit CN-08).
        // A resubmission is audited once it is committed (it may yet be
        // declined); a first attempt before, so an audit failure is
        // answered.
        // The extraction flag (#424) goes to the same log under the same
        // rule.
        let audited = grant.as_ref().is_some_and(|g| &g.requester == new.sender);
        let audit_event = audited.then(|| {
            AuditEvent::admission(&request, &admission, &new.msg.message_id, Some(&task_id))
                .with_wall_clock_clamp(clamp)
        });
        let context_id = new.msg.context_id.clone().unwrap_or_default();
        // A rejected task never reaches the runtime and gets no context. One
        // B approves gets one only B-approved messages went into.
        let approves_input = matches!(admission.decision, Decision::NeedsApproval { .. });
        // A per-requester agent's task (#425) gets its runtime context in
        // its requester's copy, at its start (rule 4b): none here.
        let in_copy = self
            .copy_gate()
            .is_some_and(|g| g.serves(&spec.agent_id, spec.mode));
        let (runtime_context, context_restarted) =
            if in_copy || matches!(admission.decision, Decision::Reject { .. }) {
                (String::new(), false)
            } else {
                self.runtime_context_for(&spec.grant_id, &context_id, approves_input, &open_tasks)?
            };
        // C18: the agent gets the words the connector built from the
        // sentence it holds, never the page's (card.md § Building the
        // words): one text part, and the file parts as sent.
        let built_msg = card.built.as_ref().map(|words| {
            let mut m = new.msg.clone();
            m.parts.retain(|p| p.text.is_none());
            m.parts
                .insert(0, batonly_core::a2a::Part::text(words.clone()));
            m
        });
        let mut t = self.new_record(
            new.sender,
            built_msg.as_ref().unwrap_or(&new.msg),
            new.modes.clone(),
            &spec,
            task_id.clone(),
            runtime_context,
            admission.evaluated_revision,
        );
        t.context_restarted = context_restarted;
        match card.card_id {
            Some(CardId::Own) => {
                t.card_id = Some(task_id.clone());
                t.version = Some(1);
            }
            Some(CardId::Of(id, version)) => {
                t.card_id = Some(id);
                t.version = Some(version);
            }
            None => {}
        }
        // A refused task is no version of a card: no change can name it,
        // and it takes no version number.
        if matches!(admission.decision, Decision::Reject { .. }) {
            t.card_id = None;
            t.version = None;
        }
        // A new starter task (admitted, or waiting for B): its requester is
        // minted here, after every refusal, so a sender refused later never
        // gets one; the store reserves the unit in the insert transaction
        // and derives the rest of the ledger from this block.
        //
        // **No refusal may be added below this point**: a requester minted
        // for a task that is then refused would be left with no unit (12Q-A-06).
        // Only a cancel on arrival, a duplicate `messageId` and the ledger's
        // own recheck can still follow, and none of them is a refusal of the
        // sender. (The admission's audit line sits below this note, after
        // `proxy.register`: a failure writing it is an error that ends the
        // admission, not a refusal of the sender, as a failed insert is.)
        if matches!(
            admission.decision,
            Decision::Admit { .. } | Decision::NeedsApproval { .. }
        ) && let Some(sg) = &admission.starter
        {
            let requester = store.ensure_requester(new.sender, now)?;
            t.starter = Some(Box::new(StarterTask {
                used: starter_used + 1,
                of: sg.of,
                cap_usd: sg.cap_usd.clone(),
                daily_budget_usd: self.starter_budget_usd(),
                requester_id: requester.to_string(),
                day: self.starter_day(now),
                key_failed: false,
                end_reason: None,
                fault: None,
                live_final_seq: None,
            }));
        }
        let first = Self::first_event_fields(&t);
        let mut start = false;
        let mut tail = Vec::new();
        match &admission.decision {
            Decision::Reject { reason, detail } => {
                if keep_without_content(&new.msg, audited) {
                    without_content(&mut t.messages);
                }
                let mut f = first;
                f.insert("reason".into(), json!(reason));
                Self::apply_silently(&mut t, TaskState::Rejected, f, detail);
                // The task never ran: its usage record and key release are
                // drawn by this request alone, so they answer it and come
                // out of A's budget like the grant below (pairing-NEW-1).
                tail = Self::mode2_tail(&t)
                    .into_iter()
                    .map(|m| Self::answering(m, new.envelope_id))
                    .collect();
            }
            Decision::NeedsApproval {
                effective_caps,
                approval_deadline,
            } => {
                t.caps = effective_caps.clone();
                t.approval_deadline = Some(*approval_deadline);
                t.approves_input = true;
                let mut f = Self::first_event_fields(&t);
                f.insert("reason".into(), json!(TaskReason::AwaitingProviderApproval));
                f.insert("waiting_on".into(), json!("provider"));
                Self::apply_silently(
                    &mut t,
                    TaskState::AuthRequired,
                    f,
                    "Waiting for B to approve this task",
                );
            }
            Decision::Admit { effective_caps } => {
                t.caps = effective_caps.clone();
                let f = Self::first_event_fields(&t);
                t.meta = Self::current_meta(&t, &f);
                start = true;
            }
        }
        let resp = JsonRpcResponse::ok(new.rpc_id.clone(), Self::task_value(&t));
        let mut out = vec![OutboxMessage {
            id: new_id(),
            recipient: new.sender.clone(),
            reply_to: new.envelope_id.map(str::to_owned),
            payload: Outbound::Response { rpc: resp },
        }];
        if admission.send_current_grant
            && let Some(g) = grant
        {
            // A named an older revision: the current one goes with the
            // answer, as `grant.revoke` once the grant is revoked (A refuses
            // a revoked grant in `grant.issue`). It answers this request, so
            // it comes out of A's budget when it is sealed (pairing-NEW-1).
            let payload = if g.status == batonly_core::grant::GrantStatus::Revoked {
                Outbound::GrantRevoke {
                    grant: g,
                    reason: String::new(),
                }
            } else {
                Outbound::GrantIssue { grant: g }
            };
            out.push(Self::answering(
                Self::message_to(&t, payload),
                new.envelope_id,
            ));
        }
        // A's by-messageId cancel overtook this SendMessage: the task is
        // stored already CANCELED, with its events, in the one insert, so a
        // crash cannot leave it SUBMITTED with the cancel forgotten (#110
        // R1). It never reaches the runtime or the proxy; A deletes the key.
        if !t.state.is_terminal()
            && (self.take_cancel_on_arrival(new.sender, &new.msg.message_id)
                || self.cancel_marked(new.sender, &new.msg.message_id))
        {
            let tr = Transition {
                state: TaskState::Canceled,
                fields: super::obj(json!({
                    "reason": TaskReason::CanceledByRequester,
                    "runtime_stopped": true,
                    "runtime_may_continue": false,
                })),
                detail: Some("Canceled by you".into()),
                message: None,
            };
            // Born terminal: the store makes no unit, so A is not told of
            // one either, neither later nor in the response built above.
            t.starter = None;
            if let Some(Outbound::Response { rpc }) = out.first_mut().map(|m| &mut m.payload)
                && let Some(meta) = rpc
                    .result
                    .as_mut()
                    .and_then(|v| v.pointer_mut("/task/metadata"))
                    .and_then(Value::as_object_mut)
            {
                for v in meta.values_mut() {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("starter");
                    }
                }
            }
            tail = self.apply(&mut t, tr);
            start = false;
        }
        out.extend(tail);
        // The key goes to the proxy before the task exists in the store, so
        // nothing (cancel, deny, revocation) can end the task between the
        // insert and the registration and leave a live key behind.
        // Only a Mode 2 or 3 task uses a key: one sent with any other task
        // is not kept (audit M2-13).
        let mut registered_guard: Option<RegisteredKey> = None;
        let registered = !t.state.is_terminal()
            && matches!(spec.mode, Mode::APaysTokens | Mode::AHostsExecution)
            && spec.credential.is_some();
        if registered && let Some(c) = &spec.credential {
            // From before the key goes in until the insert's outcome is
            // known, a panic must not leave a registered key with no task:
            // the guard stops the session when it is dropped armed (a stop
            // of a task the proxy does not know is a no-op).
            registered_guard = Some(RegisteredKey::new(
                Arc::clone(&self.inner.proxy),
                task_id.clone(),
            ));
            // Under the admission lock, so bounded: a proxy that does not
            // answer in time must not hold up a revoke's commit for ever.
            // On a timeout nothing is stored, A is told a connector fault
            // (resubmittable), and the key, if it landed, is stopped.
            let registering = self.inner.proxy.register(&task_id, c, &t.caps);
            let Ok(keystore_ref) = tokio::time::timeout(self.register_timeout(), registering).await
            else {
                batonly_core::elog!(
                    "batonly-connector: the proxy did not take the key for task {task_id} within {:?}; the task is refused",
                    self.register_timeout()
                );
                // Nothing is stored and nobody else knows the task, so the
                // lock goes first: a proxy that hangs in `register` may hang
                // in `stop` too, and must not hold a revoke's commit.
                drop(admission_guard);
                self.inner.proxy.stop(&task_id).await;
                if let Some(g) = registered_guard.take() {
                    g.disarm();
                }
                return Err(RpcError::internal(
                    &"the proxy did not take the key in time; nothing was started",
                ));
            };
            #[cfg(any(test, feature = "test-util"))]
            if self
                .inner
                .panic_after_register
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |n| n.checked_sub(1),
                )
                .is_ok()
            {
                panic!("injected: panic after the proxy took the key");
            }
            if let Some(cr) = &mut t.credential {
                cr.keystore_ref = keystore_ref;
            }
            // The response was built before; it carries no key reference.
        }
        // The audit line of the decision: after the key is in (a refusal on
        // a register timeout writes none), before the task is stored. A
        // failure ends the admission, the guard armed.
        if spec.resubmit_of.is_none()
            && let Some(e) = &audit_event
        {
            self.audit(&spec.grant_id, e.clone())?;
        }
        let rejected = t.state == TaskState::Rejected;
        let inserted = match &spec.resubmit_of {
            None => store.insert_task(&t, &out).map(|()| true),
            Some(old_id) => store
                .insert_resubmission(old_id, &t, &out, |r| {
                    if !Self::resubmittable(r) {
                        return None;
                    }
                    // A resubmitted it: the connector's hook must not, even
                    // when this attempt is rejected (A decided; B must not
                    // start an attempt A would not follow).
                    r.auto_resubmit_due = false;
                    // A rejected attempt never ran, so it does not link the
                    // old task, which stays resubmittable on B (#139),
                    // unless its wall-clock time has run out: then it is
                    // not, and A is told so in this commit (#231).
                    if !rejected {
                        Self::link_resubmitted(r, &task_id);
                    }
                    r.updated_at = now;
                    if out_of_time {
                        return Some(vec![Self::withdraw_resubmission(r, now)]);
                    }
                    Some(Vec::new())
                })
                .map(|o| o.is_some()),
        };
        // The outcome is known: the explicit handling below takes over.
        // A task that was not stored keeps its key's guard armed: every
        // such outcome returns below, the lock is dropped, and the guard
        // stops the key on a task of its own, so a proxy that hangs in
        // `stop` does not hold the admission lock. Only a stored task (or
        // none that held a key) disarms it.
        if (matches!(inserted, Ok(true)) || !registered)
            && let Some(g) = registered_guard.take()
        {
            g.disarm();
        }
        match inserted {
            Ok(true) => {
                if spec.resubmit_of.is_some()
                    && let Some(e) = audit_event
                    && let Err(err) = self.audit(&spec.grant_id, e)
                {
                    // The response is queued with the task: logged only.
                    batonly_core::elog!("batonly-connector: audit of a resubmission: {err}");
                }
                if audited {
                    self.flag_extraction(&t, &new.msg);
                }
            }
            Ok(false) => return Ok(Admitted::Done(None)),
            // A concurrent retry of the same message won the race.
            Err(StoreError::Duplicate) => {
                let existing = store
                    .task_by_message(new.sender, &new.msg.message_id)?
                    .ok_or_else(RpcError::not_found)?;
                return Ok(Admitted::Done(Some(Self::task_value(&existing))));
            }
            // The ledger's own recheck refused (a race the admission lock
            // did not cover: an unpair, or a day that moved): no task, no
            // unit; A retries.
            Err(e @ (StoreError::StarterLimit | StoreError::NoCurrentDevice)) => {
                batonly_core::elog!(
                    "batonly-connector: a starter admission was refused by the ledger: {e}"
                );
                drop(admission_guard);
                return Ok(Admitted::LedgerRefused);
            }
            Err(e) => return Err(e.into()),
        }
        drop(admission_guard);
        if start {
            self.flush().await;
            self.start_task(&task_id).await;
        } else if t.state == TaskState::AuthRequired {
            // B is shown the files' contents before deciding.
            Box::pin(self.load_file_previews(&task_id)).await;
        }
        Ok(Admitted::Done(Some(Self::task_value(&t))))
    }

    /// What admission needs of B's starter side for a Mode 1 task on an agent
    /// whose grant has a starter policy, read under the admission lock:
    /// the free units left, today's budget fit and the churn bound. Also the
    /// units already used (counted plus reserved). A sender with no
    /// requester yet has none counted, and none is minted here.
    ///
    /// `configured` is [`super::Config::starter_configured`], which the
    /// daemon sets only from the bound starter key; `key_failed` is the
    /// in-memory flag a refused key sets ([`Orchestrator::starter_key_failed`]).
    fn starter_context(
        &self,
        grant: Option<&batonly_core::grant::Grant>,
        req: &TaskRequest,
        now: Timestamp,
        deny: bool,
    ) -> Result<(StarterContext, u64), StoreError> {
        let Some(p) = grant
            .and_then(|g| g.agent(&req.agent_id))
            .and_then(AgentGrant::starter_policy)
            .filter(|_| req.mode == Mode::BHosts)
        else {
            return Ok((StarterContext::default(), 0));
        };
        let store = &self.inner.store;
        let requester = store.requester_for_device(&req.sender)?;
        let (ledger, streak, rotating) = match &requester {
            Some(r) => (
                store.starter_ledger(r, &req.agent_id)?,
                store.starter_streak(r)?,
                store.rotation_until(r)?.is_some(),
            ),
            None => (StarterLedger::default(), (0, None), false),
        };
        let used = ledger.counted.saturating_add(ledger.reserved);
        let today = self.starter_day(now);
        let day = store.starter_day(&today)?;
        // A day before the latest one seen (a clock set back) books nothing.
        let moved_back = store
            .starter_latest_day()?
            .is_some_and(|latest| today < latest);
        let fits = crate::starter::day_fits(
            day.spent_pico,
            day.reserved_pico,
            &p.spend_usd,
            &self.starter_budget_usd(),
        ) && !moved_back;
        Ok((
            StarterContext {
                configured: self.inner.config.starter_configured && !deny,
                // A key rotation waits for B's re-check: unavailable until it
                // is settled (12Q-P-06).
                paused: rotating || self.starter_paused(),
                key_failed: self
                    .inner
                    .starter_key_failed
                    .load(std::sync::atomic::Ordering::SeqCst),
                day_fits: fits,
                churn_wait: crate::starter::churn_wait(streak.0, streak.1, now),
                remaining: p.tasks.saturating_sub(used),
                stored: false,
            },
            used,
        ))
    }

    /// This friend's tasks in the new task's conversation, under its grant
    /// and agent: a card the store no longer keeps is not among them.
    fn conversation_of(
        &self,
        new: &NewTask<'_>,
        spec: &TaskSpec,
    ) -> Result<Vec<TaskRecord>, StoreError> {
        let context = new.msg.context_id.as_deref().unwrap_or_default();
        Ok(self
            .inner
            .store
            .list_tasks(new.sender, Some(context), None, CARD_CONTEXT_TASKS)?
            .into_iter()
            .filter(|t| t.grant_id == spec.grant_id && t.agent_id == spec.agent_id)
            .collect())
    }

    /// card.md's rules 2 to 8 for a new task to an agent offered as cards
    /// (`offer`), with this friend's conversation as the store holds it
    /// (called under the admission lock).
    fn card_check(
        &self,
        new: &NewTask<'_>,
        spec: &TaskSpec,
        offer: &AgentOffer,
    ) -> Result<Result<CardOutcome, cards::Refusal>, StoreError> {
        let all = self.conversation_of(new, spec)?;
        // The sentence record of a first pass. A read that fails is a
        // fault (`-32603`), never "the card changed": nothing is refused
        // in its name and no card is sent for it.
        let record = match (&spec.card, spec.skill_id.as_deref(), self.cards_hook()) {
            (Some(c), Some(skill), Some(h)) if c.gaps.is_some() => Some(
                h.sentence_record(&spec.grant_id, &spec.agent_id, skill)
                    .map_err(|e| StoreError::Corrupt(format!("a card's sentence record: {e}")))?,
            ),
            _ => None,
        };
        Ok(Self::card_rules(new, spec, offer, &all, record.as_ref()))
    }

    /// [`Self::card_check`] on this friend's conversation (`in_context`).
    fn card_rules(
        new: &NewTask<'_>,
        spec: &TaskSpec,
        offer: &AgentOffer,
        in_context: &[TaskRecord],
        record: Option<&Option<cards::SentenceRecord>>,
    ) -> Result<CardOutcome, cards::Refusal> {
        let invalid = |detail| cards::Refusal::InvalidParams {
            reason: None,
            detail,
        };
        let mut as_sent = new.msg.clone();
        as_sent
            .reference_task_ids
            .clone_from(&new.reference_task_ids);
        let (kind, files) =
            cards::classify(spec.skill_id.as_deref(), spec.card.as_ref(), &as_sent)?;
        // An agent not offered as cards takes a change and nothing else
        // that carries a card.
        let no_cards = offer.cards().is_none();
        if no_cards && !matches!(kind, cards::Kind::Change { .. }) {
            return Err(invalid("a card to an agent that is not offered as cards"));
        }
        // A conversation past the window can't be judged: refused.
        if in_context.len() >= CARD_CONTEXT_TASKS as usize {
            return Err(invalid("this conversation has too many tasks for a card"));
        }
        let mut change = None;
        let mut card_id = CardId::Own;
        let mut fresh = false;
        match &kind {
            cards::Kind::First { .. } | cards::Kind::SomethingElse { .. }
                if in_context.iter().any(|t| t.card_id.is_some()) =>
            {
                return Err(invalid("this conversation already has a card"));
            }
            cards::Kind::First {
                skill,
                card_revision,
                ..
            } => {
                let current = offer
                    .card_list()
                    .get(*skill)
                    .map(|c| c.sentence.fingerprint());
                // No hook (no daemon) or no record: no pass is fresh.
                fresh = match (current, record) {
                    (Some(current), Some(rec)) => {
                        cards::SentenceRecord::fresh(rec.as_ref(), &current, *card_revision)
                    }
                    _ => false,
                };
            }
            cards::Kind::Change { change_of, .. } => {
                // The card's versions the store still keeps. Each version
                // ages out 30 days after it ended, Version 1 first; the
                // card is kept while any of them is (C21), since the
                // conversation is kept with the context's last task.
                // On an agent not offered as cards the first pass was a plain
                // task with no card ID: it is Version 1, named by its task ID.
                let versions: Vec<&TaskRecord> = in_context
                    .iter()
                    .filter(|t| {
                        t.card_id.as_deref() == Some(*change_of)
                            || (no_cards
                                && t.card_id.is_none()
                                && (t.task_id == *change_of
                                    || t.resubmit_of.as_deref() == Some(*change_of))
                                // A refused or never-started task is no piece
                                // to change (as a refused card is none).
                                && t.runtime.maybe_submitted()
                                && !t.runtime.context_id.is_empty())
                    })
                    .collect();
                if let Some(kept) = versions.first() {
                    if kept.skill_id != spec.skill_id {
                        return Err(invalid("a change names its card's skill"));
                    }
                    change = Some(if versions.iter().any(|t| !t.state.is_terminal()) {
                        cards::ChangeOf::Open
                    } else {
                        cards::ChangeOf::Kept
                    });
                }
                card_id = CardId::Of((*change_of).to_owned(), next_version(&versions));
            }
            cards::Kind::SomethingElse { .. } | cards::Kind::Bare => {}
        }
        let built = cards::check(&kind, files, &offer.card_list(), change, fresh)?;
        // The file a pass may carry is at most `card_file_bytes`, the
        // Agent Card's limits on an agent offered as cards: over them is
        // `input_too_large`, as today.
        let file_bytes: u64 = new
            .msg
            .parts
            .iter()
            .filter_map(BlobRef::from_part)
            .fold(0u64, |n, b| n.saturating_add(b.size));
        if file_bytes > cards::CARD_FILE_BYTES {
            return Err(cards::Refusal::Reject {
                reason: TaskReason::InputTooLarge,
                detail: "the file is larger than a card takes (about 5 pages)",
                send_cards: false,
            });
        }
        Ok(CardOutcome {
            built,
            card_id: Some(card_id),
            send_cards: false,
        })
    }

    /// A new task's record in `SUBMITTED`, before admission's outcome is
    /// applied: `msg` is A's first message, `spec` what the task asks for.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_record(
        &self,
        sender: &DeviceId,
        msg: &Message,
        modes: Vec<String>,
        spec: &TaskSpec,
        task_id: String,
        runtime_context: String,
        evaluated_revision: Option<u64>,
    ) -> TaskRecord {
        let now = self.now();
        let attachments: Vec<Attachment> = rebuild_for_runtime(msg, "", String::new())
            .map(|(_, a)| a)
            .unwrap_or_default();
        let info = self.inner.adapter.info();
        TaskRecord {
            task_id,
            requester: sender.clone(),
            context_id: msg.context_id.clone().unwrap_or_default(),
            message_id: msg.message_id.clone(),
            grant_id: spec.grant_id.clone(),
            grant_revision: evaluated_revision.unwrap_or(spec.grant_revision),
            agent_id: spec.agent_id.clone(),
            skill_id: spec.skill_id.clone(),
            mode: spec.mode,
            caps: spec.caps.clone().unwrap_or_default(),
            consumption: crate::store::Consumption::default(),
            started_at: spec.started_at,
            attempt: spec.attempt,
            resubmit_of: spec.resubmit_of.clone(),
            resubmitted_as: None,
            state: TaskState::Submitted,
            meta: serde_json::Map::new(),
            status_message: None,
            status_at: now,
            runtime: RuntimeBinding {
                kind: info.kind,
                version: info.version,
                context_id: runtime_context,
                handle: None,
                session_key: None,
                submit_started: false,
                box_probe_failed: false,
            },
            messages: vec![msg.clone()],
            attachments,
            credential: spec.credential.as_ref().map(|c| CredentialRef {
                credential_id: c.credential_id.as_str().to_owned(),
                provider: c.provider,
                format: c.format,
                expires_at: c.expires_at,
                keystore_ref: None,
                requested_for: None,
                replaced: Vec::new(),
            }),
            accepted_output_modes: modes,
            approval_deadline: None,
            mid_task_approval: false,
            approves_input: false,
            answer_approval: false,
            answer_in_unapproved_task: false,
            agent_question: None,
            runtime_request: None,
            context_restarted: false,
            input_since: None,
            partial_artifacts: Vec::new(),
            artifacts: Vec::new(),
            result_blobs: Vec::new(),
            created_at: now,
            updated_at: now,
            terminal_at: None,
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
            mode3: spec.mode3.clone(),
            starter: None,
            upstream_failure: None,
            reply_withheld: false,
            reply_would_withhold: false,
            reply_withheld_class: None,
            card_id: spec.card_id.clone(),
            version: spec.version,
            web_pages: None,
        }
    }

    /// Set a first state on a record not yet stored (no event: the
    /// response carries it).
    pub(super) fn apply_silently(
        t: &mut TaskRecord,
        state: TaskState,
        mut fields: serde_json::Map<String, Value>,
        detail: &str,
    ) {
        fields.insert("detail".into(), json!(detail));
        t.state = state;
        t.status_message = Some(Message::agent_text(new_id(), detail));
        if state.is_terminal() {
            t.terminal_at = Some(t.status_at);
        }
        t.meta = Self::current_meta(t, &fields);
    }

    /// A answers `INPUT_REQUIRED` (task-lifecycle.md § Input-required).
    async fn follow_up(&self, sender: &DeviceId, task_id: &str, msg: Message) -> RpcResult {
        let t = self.own_task(sender, task_id)?;
        if t.messages.iter().any(|m| m.message_id == msg.message_id) {
            return Ok(Self::task_value(&t));
        }
        // An unverified pair, or one whose pinned key can't be used, feeds
        // nothing more into a running task.
        match self.peer_refusal(sender) {
            Some(TaskReason::PeerKeyUnusable) => {
                batonly_core::elog!(
                    "batonly-connector: refused an answer from {sender}: its encryption key can't be used (peer_key_unusable); it needs pairing again"
                );
                return Err(invalid(
                    "B's connector can't send anything to this device (its encryption key can't be used); pair again",
                )
                .reason(TaskReason::PeerKeyUnusable));
            }
            Some(_) => {
                return Err(invalid(
                    "B's connector accepts nothing new from this device until the pair is re-verified with both users present",
                )
                .reason(TaskReason::PeerUnverified));
            }
            None => {}
        }
        let grant = self.inner.store.grant(&t.grant_id)?;
        if let Err(r) = policy::check_follow_up(grant.as_ref(), sender, &t.grant_id, &t.agent_id) {
            let mut e = RpcError::new(r.code, "follow-up refused");
            e.reason = r.reason.map(TaskReason::as_str);
            return Err(e);
        }
        match t.state {
            TaskState::InputRequired => {}
            TaskState::AuthRequired => {
                return Err(invalid("the task is waiting for B")
                    .reason(TaskReason::AwaitingProviderApproval));
            }
            s => {
                return Err(invalid(format!(
                    "the task is {}, not waiting for input; send a new task in the same context",
                    s.as_str()
                )));
            }
        }
        if msg.inline_bytes() > MAX_INLINE_TEXT_BYTES || msg.has_raw_parts() {
            return Err(
                invalid("inline text over 32 KiB or raw parts; send files as blobs")
                    .reason(TaskReason::InputTooLarge),
            );
        }
        // Turns the task already used count against the cap.
        let turns_left = t.caps.turns.map(|c| c.saturating_sub(t.consumption.turns));
        if let Err(detail) = self
            .check_runtime_text(&msg)
            .and_then(|()| self.check_files(&msg, turns_left))
        {
            return Err(invalid(detail).reason(TaskReason::InputTooLarge));
        }
        if msg.has_tag_chars() {
            return Err(invalid(
                "the message has Unicode tag characters (U+E0000-U+E007F), which hide text from B",
            )
            .reason(TaskReason::InputHiddenText));
        }
        let offer = &self.offer_for(&t.agent_id, grant.as_ref());
        // A card task keeps the answer rules even if the owner's record is
        // gone or can't be read now (fail closed).
        if t.card_id.is_some() || offer.cards().is_some() || matches!(offer.owner, Some(Err(_))) {
            check_card_answer(&msg)?;
        }
        let files = rebuild_for_runtime(&msg, "", String::new())
            .map_err(|e| invalid(e.to_string()))?
            .1;
        // Under B's approval, the answer waits for B before the runtime
        // gets it, as the task's first message did.
        if t.approves_input
            || policy::skill_needs_approval(
                grant.as_ref(),
                &t.agent_id,
                t.skill_id.as_deref(),
                t.mode,
                offer,
            )
        {
            return self
                .answer_awaits_approval(task_id, msg, files, grant.as_ref())
                .await;
        }
        // The answer and the state change commit together.
        let updated = self
            .transition(task_id, |t| {
                (t.state == TaskState::InputRequired).then(|| {
                    t.messages.push(msg);
                    t.attachments.extend(files);
                    t.input_since = None;
                    Transition::new(TaskState::Working, json!({}), None)
                })
            })?
            .ok_or_else(|| invalid("the task is no longer waiting for input"))?;
        if let Some(answer) = updated.messages.last() {
            self.flag_extraction(&updated, answer);
        }
        self.flush().await;
        self.submit_answer_and_drive(task_id).await;
        Ok(Self::task_value(&updated))
    }

    /// A's answer to `INPUT_REQUIRED` in a task under B's approval: stored
    /// with the task, which goes `WORKING` (A answered) and then
    /// `AUTH_REQUIRED` waiting for B, in one commit. Nothing reaches the
    /// runtime until B approves (`Orchestrator::approve`).
    async fn answer_awaits_approval(
        &self,
        task_id: &str,
        msg: Message,
        files: Vec<Attachment>,
        grant: Option<&batonly_core::grant::Grant>,
    ) -> RpcResult {
        let Some(t) = self.inner.store.task(task_id)? else {
            return Err(RpcError::not_found());
        };
        let deadline = grant.map(|g| self.approval_deadline(&t, g.timeouts.approval_s));
        let updated = self
            .inner
            .store
            .update_task(task_id, |r| {
                (r.state == TaskState::InputRequired).then(|| {
                    r.messages.push(msg);
                    r.attachments.extend(files);
                    r.input_since = None;
                    let mut out =
                        self.apply(r, Transition::new(TaskState::Working, json!({}), None));
                    r.answer_approval = true;
                    r.mid_task_approval = false;
                    r.runtime_request = None;
                    r.answer_in_unapproved_task = !r.approves_input;
                    r.approves_input = true;
                    r.approval_deadline = deadline;
                    out.extend(self.apply(
                        r,
                        Transition::new(
                            TaskState::AuthRequired,
                            json!({
                                "reason": TaskReason::AwaitingProviderApproval,
                                "waiting_on": "provider",
                            }),
                            Some("Waiting for B to approve your answer"),
                        ),
                    ));
                    out
                })
            })?
            .ok_or_else(|| invalid("the task is no longer waiting for input"))?;
        if let Some(answer) = updated.messages.last() {
            self.flag_extraction(&updated, answer);
        }
        self.flush().await;
        Box::pin(self.load_file_previews(task_id)).await;
        Ok(Self::task_value(&updated))
    }

    /// #424: audit `msg` (A's first message to `t`, or an answer) as an
    /// extraction attempt when its text matches the pattern set
    /// ([`crate::disclosure::message_extraction_rule`]). A flag only: the
    /// task goes on as it would have, and an audit failure is logged, not
    /// answered (A's request has been taken already).
    fn flag_extraction(&self, t: &TaskRecord, msg: &Message) {
        let Some(rule) = crate::disclosure::message_extraction_rule(msg) else {
            return;
        };
        // The message ID as the admission record holds it: A chooses it,
        // and it is at most [`MAX_ID_BYTES`] (`check_echoed_sizes`, as the
        // skill ID is), so the flag carries no more of A's than the
        // admission record already does.
        let e = AuditEvent::ExtractionFlag {
            task_id: t.task_id.clone(),
            message_id: msg.message_id.clone(),
            requester: t.requester.as_str().to_owned(),
            skill_id: t.skill_id.clone(),
            rule: rule.to_owned(),
        };
        if let Err(err) = self.audit(&t.grant_id, e) {
            batonly_core::elog!("batonly-connector: audit of an extraction flag: {err}");
        }
    }

    /// A resubmits a failed task (task-lifecycle.md § Resubmission, by A).
    async fn resubmission(
        &self,
        new: NewTask<'_>,
        old_id: &str,
        sc: TaskSidecar,
    ) -> Result<(Value, bool), RpcError> {
        let old = self.own_task(new.sender, old_id)?;
        let same_context = new.msg.context_id.as_deref() == Some(old.context_id.as_str());
        // The connector already resubmitted it by itself (A sent this before
        // it heard): that attempt is the answer.
        if same_context && let Some(existing) = self.connector_attempt_of(&old) {
            return self
                .answer_with_attempt(&existing, sc.credential, new.envelope_id)
                .await
                .map(|v| (v, false));
        }
        let credential = sc.credential.clone();
        let spec = self.next_attempt_spec(&old, sc.credential)?;
        if !(same_context && Self::resubmittable(&old)) || self.card_moved_on(&old) {
            return self
                .reject_resubmission(&new, &spec, &old)
                .map(|v| (v, true));
        }
        // The attempt takes A's context's runtime context; where the lost
        // turn blocks the old one (Hermes), that is a fresh one by now.
        // Usually done when the old task was interrupted; again here in
        // case the connector died in between.
        self.leave_lost_turn_context(&old)?;
        // C18: a card task's attempt gets the words the connector built
        // for it, never A's new text.
        let mut new = new;
        if old.card_id.is_some()
            && let Some(first) = old.messages.first()
        {
            new.msg.parts.clone_from(&first.parts);
        }
        if let Some(v) = self.admit_new(&new, spec).await? {
            return Ok((v, true));
        }
        // It stopped being resubmittable while this was admitted.
        let old = self.own_task(new.sender, old_id)?;
        if let Some(existing) = self.connector_attempt_of(&old) {
            return self
                .answer_with_attempt(&existing, credential, new.envelope_id)
                .await
                .map(|v| (v, false));
        }
        let spec = self.next_attempt_spec(&old, None)?;
        self.reject_resubmission(&new, &spec, &old)
            .map(|v| (v, true))
    }

    /// Answer A's resubmission of a task with the attempt the connector
    /// already started for it. A Mode 2 key A sent with it becomes that
    /// attempt's key if it is still waiting for one; otherwise it is
    /// released at once, in answer to the request's envelope
    /// (`envelope_id`).
    async fn answer_with_attempt(
        &self,
        existing: &TaskRecord,
        credential: Option<batonly_core::a2a::Credential>,
        envelope_id: Option<&str>,
    ) -> RpcResult {
        if let Some(c) = credential {
            if existing.mode == Mode::APaysTokens
                && existing.credential.is_none()
                && existing.state == TaskState::Submitted
            {
                self.first_credential(existing, c, envelope_id).await?;
            } else {
                let m = Self::answering(
                    Self::message_to(
                        existing,
                        Outbound::CredentialRelease {
                            task_id: existing.task_id.clone(),
                            credential_id: c.credential_id.as_str().to_owned(),
                            reason: "not_needed".into(),
                        },
                    ),
                    envelope_id,
                );
                self.inner.store.enqueue(self.now(), &[m])?;
            }
        }
        let current = self
            .inner
            .store
            .task(&existing.task_id)?
            .unwrap_or_else(|| existing.clone());
        Ok(Self::task_value(&current))
    }

    /// Whether card task `old` may no longer have a new attempt because its
    /// card moved on (C21, one version at a time): another version of the
    /// card is open, or a later version was admitted. Its resubmission would
    /// run beside or after a newer version under the old number. A store
    /// error says it moved on (fails closed). A task with no card: false.
    pub(super) fn card_moved_on(&self, old: &TaskRecord) -> bool {
        let Some(card) = old.card_id.as_deref() else {
            return false;
        };
        let version = old.version.unwrap_or(1);
        let Ok(tasks) = self.inner.store.list_tasks(
            &old.requester,
            Some(&old.context_id),
            None,
            CARD_CONTEXT_TASKS,
        ) else {
            return true;
        };
        tasks.iter().any(|u| {
            u.task_id != old.task_id
                && u.card_id.as_deref() == Some(card)
                && u.grant_id == old.grant_id
                && u.agent_id == old.agent_id
                && (!u.state.is_terminal() || u.version.unwrap_or(1) > version)
        })
    }

    /// Whether `old` may have a new attempt: it ended `FAILED` with
    /// `resubmittable: true` and has none yet.
    pub(super) fn resubmittable(old: &TaskRecord) -> bool {
        old.state == TaskState::Failed
            && old.resubmitted_as.is_none()
            && old.meta.get("resubmittable").and_then(Value::as_bool) == Some(true)
    }

    /// What the next attempt of `old` asks for (task-lifecycle.md §
    /// Resubmission): the same grant at its current revision, agent, skill
    /// and mode; `attempt + 1`; the caps earlier attempts left; the first
    /// attempt's start for wall-clock; `credential`, the new Mode 2 key.
    pub(super) fn next_attempt_spec(
        &self,
        old: &TaskRecord,
        credential: Option<batonly_core::a2a::Credential>,
    ) -> Result<TaskSpec, StoreError> {
        let grant_revision = self
            .inner
            .store
            .grant(&old.grant_id)?
            .map_or(old.grant_revision, |g| g.revision);
        Ok(TaskSpec {
            grant_id: old.grant_id.clone(),
            grant_revision,
            agent_id: old.agent_id.clone(),
            skill_id: old.skill_id.clone(),
            mode: old.mode,
            caps: Some(remaining_caps(&old.caps, &old.consumption)),
            credential,
            attempt: old.attempt + 1,
            resubmit_of: Some(old.task_id.clone()),
            started_at: old.started_at,
            mode3: old.mode3.clone(),
            card: None,
            card_id: old.card_id.clone(),
            version: old.version,
        })
    }

    /// Point `old` at its new attempt `new_id`, in the record and in the
    /// metadata A sees.
    pub(super) fn link_resubmitted(old: &mut TaskRecord, new_id: &str) {
        old.resubmitted_as = Some(new_id.to_owned());
        old.meta.insert("resubmitted_as".into(), json!(new_id));
    }

    fn reject_resubmission(
        &self,
        new: &NewTask<'_>,
        spec: &TaskSpec,
        old: &TaskRecord,
    ) -> RpcResult {
        let now = self.now();
        let mut t = old.clone();
        t.task_id = new_id();
        t.message_id.clone_from(&new.msg.message_id);
        t.messages = vec![new.msg.clone()];
        // Owning the old task does not make the sender the grant's
        // requester: the grant says, as for the audit record below.
        let from_requester = matches!(
            self.inner.store.grant(&old.grant_id),
            Ok(Some(g)) if &g.requester == new.sender
        );
        if keep_without_content(&new.msg, from_requester) {
            without_content(&mut t.messages);
        }
        t.attempt = spec.attempt;
        t.resubmit_of.clone_from(&spec.resubmit_of);
        t.resubmitted_as = None;
        t.credential = None;
        t.artifacts = Vec::new();
        t.partial_artifacts = Vec::new();
        t.result_blobs = Vec::new();
        t.runtime.handle = None;
        t.created_at = now;
        t.updated_at = now;
        t.status_at = now;
        let mut f = Self::first_event_fields(&t);
        f.insert("reason".into(), json!(TaskReason::NotResubmittable));
        Self::apply_silently(
            &mut t,
            TaskState::Rejected,
            f,
            "the earlier task cannot be resubmitted",
        );
        let resp = JsonRpcResponse::ok(new.rpc_id.clone(), Self::task_value(&t));
        let out = [OutboxMessage {
            id: new_id(),
            recipient: new.sender.clone(),
            reply_to: new.envelope_id.map(str::to_owned),
            payload: Outbound::Response { rpc: resp },
        }];
        self.inner.store.insert_task(&t, &out)?;
        // The response is queued with the task: an audit failure from here
        // on is logged, not answered a second time.
        let audited = match self.inner.store.grant(&t.grant_id) {
            // The grant's own requester only, as at admission.
            Ok(Some(g)) if &g.requester != new.sender => Ok(()),
            Ok(Some(_)) => self
                .audit(
                    &t.grant_id,
                    AuditEvent::Admission {
                        message_id: t.message_id.clone(),
                        task_id: Some(t.task_id.clone()),
                        requested_revision: t.grant_revision,
                        evaluated_revision: None,
                        agent_id: t.agent_id.clone(),
                        skill_id: t.skill_id.clone(),
                        mode: t.mode,
                        outcome: crate::audit::AdmissionOutcome::Rejected,
                        reason: Some(TaskReason::NotResubmittable),
                        wall_clock_clamped: None,
                    },
                )
                // The refused attempt shows A's text in activity too, so the
                // flag goes to the log as for any new task (#424).
                .map(|()| self.flag_extraction(&t, &new.msg)),
            Ok(None) => Ok(()),
            Err(e) => {
                batonly_core::elog!("batonly-connector: audit of refused resubmission: {e}");
                Ok(())
            }
        };
        if let Err(e) = audited {
            batonly_core::elog!("batonly-connector: audit of refused resubmission: {e}");
        }
        Ok(Self::task_value(&t))
    }

    /// A's text as the runtime will get it, framed and guarded (#141),
    /// against the runtime's message limit: within A's 32 KiB the guard
    /// can still take it past OpenClaw's, and the run would then fail
    /// after admission (and maybe B's approval). Checked wherever a message
    /// is admitted: a new task, an answer, a resubmission.
    pub(super) fn check_runtime_text(&self, msg: &Message) -> Result<(), String> {
        let n = crate::passthrough::runtime_inline_bytes(msg);
        let max = self.inner.adapter.capabilities().max_inline_text_bytes;
        if n > max {
            return Err(format!(
                "the message is {n} bytes as B's agent gets it (each text part with a framing line, and an invisible guard before every '/' that starts a word), over the {max} bytes B's runtime takes; send less text, or fewer '/', or send it as a file"
            ));
        }
        Ok(())
    }

    /// Files in A's message against the Agent Card limits: the count, and
    /// each file's size and media type against what the runtime takes
    /// ([`Self::file_limits`]), before any blob is fetched; and, under a
    /// Mode 2 `turns` cap, that the file turns they need leave room for A's
    /// message (each file turn is at least one model call).
    fn check_files(&self, msg: &Message, turns_cap: Option<u64>) -> Result<(), String> {
        let files: Vec<(&batonly_core::a2a::Part, BlobRef)> = msg
            .parts
            .iter()
            .filter_map(|p| BlobRef::from_part(p).map(|r| (p, r)))
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let cfg = &self.inner.config;
        if files.len() > cfg.max_files {
            return Err(format!("at most {} files per message", cfg.max_files));
        }
        let Some(limits) = self.file_limits() else {
            return Err("this agent does not accept files".into());
        };
        // Declared sizes come from A: no overflow.
        let total = files
            .iter()
            .try_fold(0u64, |acc, (_, r)| acc.checked_add(r.size))
            .unwrap_or(u64::MAX);
        if let Some(max) = limits.max_total_bytes
            && total > max
        {
            return Err(format!(
                "files are limited to {max} bytes per message together"
            ));
        }
        let needed = limits.file_turns_for(total, files.len());
        if let Some(cap) = turns_cap
            && needed > 0
            && cap <= needed
        {
            return Err(format!(
                "the files may need up to {needed} file turns (one model call each) before your message, and the task has {cap} turns left under its cap; raise the cap above {needed} or send less text"
            ));
        }
        for (p, r) in &files {
            if r.size > limits.max_file_bytes {
                return Err(format!(
                    "files are limited to {} bytes",
                    limits.max_file_bytes
                ));
            }
            let media = p
                .media_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            if !crate::runtime::media_type_accepted(media, &limits.media_types) {
                return Err(format!(
                    "files of type {media} are not accepted (B's agent reads files as text only); accepted: {}",
                    limits.media_types.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// The files this connector accepts: the runtime's limits, capped by
    /// [`super::Config::max_file_bytes`]. The Agent Card advertises the same.
    pub(super) fn file_limits(&self) -> Option<crate::runtime::FileLimits> {
        self.inner
            .adapter
            .file_limits()
            .map(|f| crate::runtime::FileLimits {
                max_file_bytes: f.max_file_bytes.min(self.inner.config.max_file_bytes),
                ..f
            })
    }
}

/// An inbound message that may become a task.
struct NewTask<'a> {
    /// The message's `referenceTaskIds`, as sent (the stored message has
    /// none).
    reference_task_ids: Vec<String>,
    sender: &'a DeviceId,
    envelope_id: Option<&'a str>,
    rpc_id: &'a Value,
    msg: Message,
    modes: Vec<String>,
}

/// What one admission came to.
enum Admitted {
    /// Answered (`None`: a resubmission that was declined).
    Done(Option<Value>),
    /// The ledger refused the starter reservation at the insert.
    LedgerRefused,
}

/// C18: an answer on an agent offered as cards is one text part, within
/// card.md's rule and `card_answer_chars`, else `-32602` (with the reason).
fn check_card_answer(msg: &Message) -> Result<(), RpcError> {
    let [part] = &msg.parts[..] else {
        return Err(invalid("an answer is exactly one text part"));
    };
    let Some(text) = part.text.as_deref() else {
        return Err(invalid("an answer is exactly one text part"));
    };
    match cards::check_free_text(cards::FreeText::Answer, text) {
        Ok(()) => Ok(()),
        Err(cards::Refusal::InvalidParams { detail, .. }) => Err(invalid(detail)),
        Err(cards::Refusal::Reject { reason, detail, .. }) => Err(invalid(detail).reason(reason)),
    }
}

/// The card ID a new card task gets.
#[derive(Debug, Default)]
enum CardId {
    /// Its own task ID: a first pass or "Something else" (Version 1).
    #[default]
    Own,
    /// The card a change names, and the change's version number.
    Of(String, u32),
}

/// The version a change of a card gets (card.md § Versions of a piece):
/// one more than the highest of the card's kept `versions`. A resubmission
/// keeps its attempt's number, so the highest, not the count. A version
/// stored before C21 has no number and counts as 1.
fn next_version(versions: &[&TaskRecord]) -> u32 {
    versions
        .iter()
        .map(|t| t.version.unwrap_or(1))
        .max()
        .unwrap_or(1)
        .saturating_add(1)
}

/// What the card checks came to for an admitted card task.
#[derive(Debug, Default)]
struct CardOutcome {
    /// The words of a first pass.
    built: Option<String>,
    /// The card ID to record.
    card_id: Option<CardId>,
    /// Send the friend's current cards before the answer (rule 4).
    send_cards: bool,
}

/// Whether `d` refuses at a step before the card checks (the grant, the
/// agent, the skill: card.md § What the connector refuses, rule 1), so
/// that refusal stands.
fn refused_before_cards(d: &Decision) -> bool {
    matches!(
        d,
        Decision::Reject {
            reason: TaskReason::GrantUnknown
                | TaskReason::GrantRevoked
                | TaskReason::GrantExpired
                | TaskReason::AgentNotShared
                | TaskReason::SkillDenied
                | TaskReason::PlainChatDenied
                | TaskReason::SkillUnknown
                | TaskReason::Mode3NotOwnDevice,
            ..
        }
    )
}

/// The most tasks of one conversation the card checks look at.
pub(super) const CARD_CONTEXT_TASKS: u32 = 1_000;

/// What a new task asks for.
#[derive(Clone)]
pub(super) struct TaskSpec {
    pub(super) grant_id: batonly_core::types::Uuid7,
    pub(super) grant_revision: u64,
    pub(super) agent_id: String,
    pub(super) skill_id: Option<String>,
    pub(super) mode: Mode,
    pub(super) caps: Option<Caps>,
    pub(super) credential: Option<batonly_core::a2a::Credential>,
    pub(super) attempt: u32,
    pub(super) resubmit_of: Option<String>,
    pub(super) started_at: Option<batonly_core::types::Timestamp>,
    /// A's untyped `mode3` sidecar block.
    pub(super) mode3: Option<serde_json::Value>,
    /// The sidecar's `card` (C18), on a first attempt.
    pub(super) card: Option<batonly_core::a2a::CardPass>,
    /// The card ID a resubmission keeps ([`TaskRecord::card_id`]).
    pub(super) card_id: Option<String>,
    /// The version a resubmission keeps ([`TaskRecord::version`]).
    pub(super) version: Option<u32>,
}

/// The original caps minus what earlier attempts used (wall-clock is
/// carried by `started_at` instead). Consumption comes from the Mode 2 proxy
/// (#17, #18); until it reports, nothing is subtracted.
fn remaining_caps(caps: &Caps, used: &crate::store::Consumption) -> Caps {
    Caps {
        spend_usd: match (&caps.spend_usd, &used.spend_usd) {
            (Some(c), Some(u)) => Some(usd_minus(c, u)),
            (c, _) => c.clone(),
        },
        wall_clock_s: caps.wall_clock_s,
        turns: caps.turns.map(|t| t.saturating_sub(used.turns).max(1)),
    }
}

fn usd_minus(a: &Usd, b: &Usd) -> Usd {
    let left = a.picodollars().saturating_sub(b.picodollars());
    let whole = left / 1_000_000_000_000;
    let frac = left % 1_000_000_000_000;
    let text = if frac == 0 {
        format!("{whole}.00")
    } else {
        let f = format!("{frac:012}");
        format!("{whole}.{}", f.trim_end_matches('0'))
    };
    text.parse().unwrap_or_else(|_| a.clone())
}

/// A key the Mode 2 proxy holds for a task that is not stored yet. Dropped
/// armed (a panic or a cancelled future between `register` and the insert),
/// it stops the proxy session on a task of its own, so no registered key is
/// left without a task.
struct RegisteredKey {
    proxy: Arc<dyn Mode2Proxy>,
    task_id: String,
    armed: bool,
}

impl RegisteredKey {
    fn new(proxy: Arc<dyn Mode2Proxy>, task_id: String) -> Self {
        Self {
            proxy,
            task_id,
            armed: true,
        }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for RegisteredKey {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        batonly_core::elog!(
            "batonly-connector: admission of task {} ended before the task was stored; stopping its proxy session",
            self.task_id
        );
        let (proxy, task_id) = (Arc::clone(&self.proxy), std::mem::take(&mut self.task_id));
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { proxy.stop(&task_id).await });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_caps_subtracts_use() {
        let caps = Caps {
            spend_usd: Some("0.50".parse().unwrap()),
            wall_clock_s: Some(100),
            turns: Some(10),
        };
        let used = crate::store::Consumption {
            spend_usd: Some("0.125".parse().unwrap()),
            turns: 4,
            record: None,
        };
        let r = remaining_caps(&caps, &used);
        assert_eq!(r.spend_usd.unwrap().as_str(), "0.375");
        assert_eq!(r.turns, Some(6));
        assert_eq!(r.wall_clock_s, Some(100));
        assert_eq!(
            usd_minus(&"1.00".parse().unwrap(), &"1.00".parse().unwrap()).as_str(),
            "0.00"
        );
    }
}
