//! Box runtime adapter behind the existing card/queue path.
//!
//! Incoming A2A card messages become box tasks through the daemon's
//! [`BoxTasks`] control layer: probe gate first, then the daily and per-task
//! limits, durable history, cancellation and the real box runner. Results
//! come back as the existing task artifacts: the answer text and raw file
//! parts the orchestrator turns into relay blobs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use batonly_core::a2a::{Artifact, Message, Part};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_sandbox::boxed::TaskControl;

use super::files;
use super::{
    AdapterCapabilities, AdapterError, CancelOutcome, CancelSupport, FileLimits, Readiness,
    RuntimeAdapter, RuntimeFile, RuntimeHandle, RuntimeInfo, RuntimeProtocol, RuntimeState,
    RuntimeSubmission, RuntimeUpdate, TaskPresence,
};
use crate::box_task_control::{StopKind, TaskControlError};
use crate::cards::CARD_FILE_BYTES;
use crate::daemon::box_task_run::{Attachment, TaskRecord, TaskRequest, TaskState};
use crate::daemon::box_tasks::{BoxTaskError, BoxTasks};

/// The box adapter's fixed per-service configuration.
#[derive(Debug, Clone)]
pub struct BoxAdapterConfig {
    /// Canonical box data root (`~/.config/batonly`, or a test temporary).
    pub box_data_dir: PathBuf,
    /// Which agent this box setup runs.
    pub agent: batonly_sandbox::boxed::probe::ProbeAgent,
    /// Absolute installed program path from `box-setup.json`.
    pub program: Option<PathBuf>,
}

#[derive(Clone)]
struct Slot {
    control: TaskControl,
    friend_id: String,
    task_id: String,
    result: Option<Result<TaskRecord, String>>,
}

type Slots = Arc<Mutex<HashMap<String, Slot>>>;

/// The card-path runtime adapter over a shared [`BoxTasks`] service.
pub struct BoxAdapter {
    tasks: Arc<BoxTasks>,
    config: BoxAdapterConfig,
    slots: Slots,
}

impl BoxAdapter {
    /// Build an adapter over an already-built box task service (tests build
    /// one over a fake runner).
    #[must_use]
    pub fn from_tasks(tasks: Arc<BoxTasks>, config: BoxAdapterConfig) -> Self {
        Self {
            tasks,
            config,
            slots: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The configured agent.
    #[must_use]
    pub fn agent(&self) -> batonly_sandbox::boxed::probe::ProbeAgent {
        self.config.agent
    }

    /// The canonical box data root.
    #[must_use]
    pub fn box_data_dir(&self) -> &std::path::Path {
        &self.config.box_data_dir
    }

    fn slot(&self, task_id: &str) -> Option<Slot> {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(task_id)
            .cloned()
    }
}

fn message_text(message: &Message) -> String {
    let mut lines = Vec::new();
    for part in &message.parts {
        if let Some(text) = &part.text {
            lines.push(text.clone());
        } else if let Some(data) = &part.data {
            lines.push(data.to_string());
        } else if let Some(file) = &part.filename {
            lines.push(format!("[attached file: {file}]"));
        }
    }
    lines.join("\n\n")
}

fn safe_file_name(raw: Option<&str>, index: usize) -> String {
    let base = raw.unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("");
    let mut out = String::new();
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else if ch == ' ' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('.').trim_matches('-');
    if trimmed.is_empty() {
        format!("file-{index}")
    } else {
        trimmed.chars().take(128).collect()
    }
}

fn input_attachments(files: &[RuntimeFile]) -> Vec<Attachment> {
    let mut used = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let mut name = safe_file_name(file.filename.as_deref(), index + 1);
        if !used.insert(name.clone()) {
            let (stem, ext) = match name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => (stem.to_owned(), format!(".{ext}")),
                _ => (name.clone(), String::new()),
            };
            let mut n = 2;
            loop {
                let candidate = format!("{stem}-{n}{ext}");
                if used.insert(candidate.clone()) {
                    name = candidate;
                    break;
                }
                n += 1;
            }
        }
        out.push(Attachment {
            name,
            bytes: file.bytes.to_vec(),
        });
    }
    out
}

fn media_type_for(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "md" | "markdown" | "csv" | "log") => "text/plain",
        Some("json" | "jsonl") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("xml") => "application/xml",
        Some("html" | "htm") => "text/html",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn completed_update(tasks: &BoxTasks, record: &TaskRecord) -> RuntimeUpdate {
    let mut answer = None;
    let mut artifacts = Vec::new();
    let mut file_no = 1;
    for rel in &record.result_files {
        let Ok(bytes) = tasks.read_result_file(&record.friend_id, &record.task_id, rel) else {
            continue;
        };
        if rel == "answer.md" {
            answer = Some(String::from_utf8_lossy(&bytes).into_owned());
            continue;
        }
        let name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        artifacts.push(Artifact {
            artifact_id: format!("file-{file_no}"),
            name: Some(name.clone()),
            description: None,
            parts: vec![Part {
                raw: Some(encoded),
                filename: Some(name.clone()),
                media_type: Some(media_type_for(&name)),
                ..Part::default()
            }],
            metadata: None,
            extensions: Vec::new(),
        });
        file_no += 1;
    }
    if let Some(text) = answer {
        artifacts.insert(
            0,
            Artifact {
                artifact_id: "answer".to_owned(),
                name: Some("answer".to_owned()),
                description: None,
                parts: vec![Part::text(text)],
                metadata: None,
                extensions: Vec::new(),
            },
        );
    }
    RuntimeUpdate {
        state: RuntimeState::Completed,
        message: None,
        artifacts,
    }
}

fn record_update(tasks: &BoxTasks, record: &TaskRecord) -> RuntimeUpdate {
    match record.state {
        TaskState::Queued | TaskState::Running => RuntimeUpdate::state(RuntimeState::Working),
        TaskState::Succeeded => completed_update(tasks, record),
        TaskState::Failed | TaskState::TimedOut => {
            let sign_in = record.error_code.as_deref() == Some("sign_in_required");
            let text = record
                .error
                .as_deref()
                .unwrap_or("the box task failed")
                .to_owned();
            RuntimeUpdate {
                state: RuntimeState::Failed(if sign_in {
                    super::RuntimeFailure::SignInRequired
                } else {
                    super::RuntimeFailure::Error
                }),
                message: Some(Message::agent_text("box-error", text)),
                artifacts: Vec::new(),
            }
        }
        TaskState::Stopped | TaskState::Killed => RuntimeUpdate::state(RuntimeState::Canceled),
    }
}

#[async_trait]
impl RuntimeAdapter for BoxAdapter {
    fn info(&self) -> RuntimeInfo {
        RuntimeInfo {
            kind: "boxed".to_owned(),
            version: "1".to_owned(),
        }
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            protocol: RuntimeProtocol::A2aV1_0,
            streaming: false,
            push: false,
            cancel: CancelSupport::Stops,
            file_parts: false,
            task_continuation: false,
            max_inline_text_bytes: 1024 * 1024,
            keeps_tasks_across_restart: false,
            may_resume_after_restart: false,
            poll_interval: Duration::from_millis(100),
        }
    }

    async fn readiness(&self) -> Readiness {
        let saved = crate::box_paths::BoxPaths::new(&self.config.box_data_dir).load_ready_setup();
        if !saved.is_ok_and(|setup| {
            setup.agent.id() == self.config.agent.id()
                && self.config.program.as_ref() == Some(&setup.program)
        }) {
            return Readiness::Unavailable(
                "Finish sharing setup in the app. If sharing is on, turn it off and on again."
                    .to_owned(),
            );
        }
        Readiness::Ready {
            since: Timestamp::now(),
        }
    }

    async fn submit(&self, submission: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
        // Register the stop signal before publishing the handle. Admission can
        // take longer than the interval between submission and cancellation.
        let control = TaskControl::new();
        let friend_id = submission.peer.to_string();
        let task_id = submission.task_id.clone();
        let text = message_text(&submission.message);
        let attachments = input_attachments(&submission.files);
        let request = TaskRequest {
            friend_id: friend_id.clone(),
            task_id: task_id.clone(),
            text,
            agent: Some(self.config.agent.id().to_owned()),
            attachments,
            timeout: crate::box_task_control::DEFAULT_MAX_TASK_DURATION,
        };
        {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if slots
                .get(&task_id)
                .is_some_and(|slot| slot.result.is_none())
            {
                return Err(AdapterError::Stopped);
            }
            slots.insert(
                task_id.clone(),
                Slot {
                    control: control.clone(),
                    friend_id,
                    task_id: task_id.clone(),
                    result: None,
                },
            );
        }
        let tasks = Arc::clone(&self.tasks);
        let slots = Arc::clone(&self.slots);
        let id = task_id.clone();
        tokio::spawn(async move {
            let result = tasks
                .start_controlled(request, control)
                .await
                .map_err(|error: BoxTaskError| format!("{}: {}", error.code(), error.message()));
            if let Some(slot) = slots
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&id)
            {
                slot.result = Some(result);
            }
        });
        Ok(RuntimeHandle {
            task_id,
            context_id: submission.runtime_context_id.clone(),
            session_key: None,
        })
    }

    async fn status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        let Some(Slot { result, .. }) = self.slot(&handle.task_id) else {
            return Err(AdapterError::NotFound);
        };
        Ok(match result {
            None => RuntimeUpdate::state(RuntimeState::Working),
            Some(Ok(record)) => record_update(&self.tasks, &record),
            Some(Err(message)) => RuntimeUpdate {
                state: RuntimeState::Failed(super::RuntimeFailure::Error),
                message: Some(Message::agent_text("box-error", message)),
                artifacts: Vec::new(),
            },
        })
    }

    async fn cancel(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
        let Some(Slot {
            friend_id,
            task_id,
            result,
            control,
        }) = self.slot(&handle.task_id)
        else {
            return Err(AdapterError::NotFound);
        };
        if result.is_some() {
            return Ok(CancelOutcome {
                runtime_stopped: true,
                runtime_may_continue: false,
            });
        }
        // Latch the stop even if the daemon has no registered task yet.
        // The same signal guards registration, spawn and prompt delivery.
        control.stop();
        match self.tasks.stop_with(&friend_id, &task_id, StopKind::Stop) {
            Ok(_) => {}
            Err(BoxTaskError::Control(TaskControlError::TaskNotRunning(_))) => {
                return Ok(CancelOutcome {
                    runtime_stopped: true,
                    runtime_may_continue: false,
                });
            }
            Err(error) => {
                return Err(AdapterError::Protocol(error.code().to_owned()));
            }
        }
        for _ in 0..100 {
            if self
                .slot(&handle.task_id)
                .is_some_and(|slot| slot.result.is_some())
            {
                return Ok(CancelOutcome {
                    runtime_stopped: true,
                    runtime_may_continue: false,
                });
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(CancelOutcome::NOT_STOPPED)
    }

    async fn lookup(&self, handle: &RuntimeHandle) -> Result<TaskPresence, AdapterError> {
        match self.status(handle).await {
            Ok(update) => Ok(TaskPresence::Known(update)),
            Err(AdapterError::NotFound) => Ok(TaskPresence::Unknown),
            Err(error) => Err(error),
        }
    }

    async fn drop_peer(&self, _peer: &DeviceId) -> Result<(), AdapterError> {
        Ok(())
    }

    async fn erase_friend_sessions(
        &self,
        peer: &DeviceId,
        _session_keys: &[String],
        _whole_peer: bool,
    ) -> Result<(), AdapterError> {
        let friend_id = peer.as_str();
        self.tasks.erase_friend(friend_id).await.map_err(|error| {
            AdapterError::Protocol(format!("box task erase failed: {}", error.code()))
        })?;
        crate::box_live::erase_friend_box_sessions(&self.config.box_data_dir, friend_id)
            .map_err(AdapterError::Protocol)?;
        Ok(())
    }

    fn file_limits(&self) -> Option<FileLimits> {
        Some(files::limits(
            false,
            0,
            usize::try_from(CARD_FILE_BYTES).unwrap_or(usize::MAX),
        ))
    }

    async fn stop(&self) {}
}
