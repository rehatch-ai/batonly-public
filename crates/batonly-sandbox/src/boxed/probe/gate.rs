//! Durable probe verdict storage and the pre-first-task / post-update gate.
//!
//! Sharing is allowed only when a stored report for the current agent version
//! and probe version says allowed. Missing, unreadable, corrupt or stale
//! reports never allow sharing: the gate runs the probe, stores the fail-closed
//! result and turns any non-pass into [`ProbeBlocked`].

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;

use super::model::{
    CODE_PASSED, CODE_STORE_FAILED, PROBE_REPORT_SCHEMA, PROBE_VERSION, ProbeAgent, ProbeLayout,
    ProbePhase, ProbeReport, ProbeRequest, ProbeRunner, ProbeVerdict, build_report,
    runner_error_report,
};

/// The most bytes a stored report file may have.
const MAX_REPORT_BYTES: u64 = 256 * 1024;

static NEXT_RUN: AtomicU64 = AtomicU64::new(1);

/// Failure reading or writing the stored report.
#[derive(Debug, thiserror::Error)]
pub enum ProbeStoreError {
    /// The report file could not be read or written.
    #[error("probe store i/o failed: {0}")]
    Io(#[from] std::io::Error),
    /// The report file was corrupt or larger than the cap.
    #[error("probe store is invalid: {0}")]
    Invalid(String),
}

/// Why sharing is blocked, with the full report attached.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("sharing blocked ({code}): {message}")]
pub struct ProbeBlocked {
    /// Stable top-level verdict code.
    pub code: String,
    /// Short sanitized message naming the failed checks, never secret values.
    pub message: String,
    /// The report that caused the block.
    pub report: Box<ProbeReport>,
}

impl ProbeBlocked {
    fn from_report(report: ProbeReport) -> Self {
        let failed = report.failed_codes();
        let message = if failed.is_empty() {
            format!(
                "probe verdict {} for {} version {}",
                report.code,
                report.agent.id(),
                report.version
            )
        } else {
            format!("{}: {}", report.code, failed.join(", "))
        };
        Self {
            code: report.code.clone(),
            message,
            report: Box::new(report),
        }
    }

    fn store_failed(agent: ProbeAgent, version: &str, phase: ProbePhase, detail: &str) -> Self {
        let report = ProbeReport {
            schema_version: PROBE_REPORT_SCHEMA,
            probe_version: PROBE_VERSION,
            agent,
            version: version.to_owned(),
            phase,
            verdict: ProbeVerdict::Blocked,
            code: CODE_STORE_FAILED.to_owned(),
            checks: Vec::new(),
        };
        Self {
            code: CODE_STORE_FAILED.to_owned(),
            message: detail.to_owned(),
            report: Box::new(report),
        }
    }

    /// The stored or computed report attached to this block.
    #[must_use]
    pub fn report(&self) -> &ProbeReport {
        &self.report
    }

    /// The stable blocking code.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }
}

/// Paths the probe gate uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeGateConfig {
    /// Folder holding one stored report JSON file per agent.
    pub store_dir: PathBuf,
    /// Folder under which per-run temporary probe workspaces are created.
    pub work_dir: PathBuf,
    /// The owner's real home folder the box must deny.
    pub real_home: PathBuf,
    /// The sharing sign-in folder used by the probe.
    pub sign_in_root: PathBuf,
}

/// Gate that runs probes before the first task and after an agent update.
#[derive(Clone)]
pub struct ProbeGate {
    inner: Arc<ProbeGateInner>,
}

struct ProbeGateInner {
    config: ProbeGateConfig,
    runner: Arc<dyn ProbeRunner>,
    lock: Mutex<()>,
}

impl ProbeGate {
    /// Creates a gate with the probe runner (real adapter or test fake).
    #[must_use]
    pub fn new(config: ProbeGateConfig, runner: Arc<dyn ProbeRunner>) -> Self {
        Self {
            inner: Arc::new(ProbeGateInner {
                config,
                runner,
                lock: Mutex::new(()),
            }),
        }
    }

    /// Preflight before the first task for `agent` at `version`.
    ///
    /// A valid stored report for the same agent, version and probe version is
    /// reused. Otherwise the probe runs and its result is stored, including a
    /// blocking failure. Any non-pass blocks sharing.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the stored or fresh report does not allow
    /// sharing, or storage failed closed.
    pub async fn before_first_task(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        let _guard = self.inner.lock.lock().await;
        match self.load_report(agent) {
            Ok(Some(existing))
                if existing.probe_version == PROBE_VERSION
                    && existing.agent == agent
                    && existing.version == version =>
            {
                if existing.allows_sharing() {
                    Ok(existing)
                } else {
                    Err(ProbeBlocked::from_report(existing))
                }
            }
            Ok(Some(existing)) => {
                // Version or probe version changed without an explicit update
                // call: drop the stale verdict first, then re-check fail closed.
                if let Err(error) = self.clear_report(agent) {
                    return Err(ProbeBlocked::store_failed(
                        agent,
                        version,
                        ProbePhase::AfterUpdate,
                        &format!("stale probe report could not be cleared: {error}"),
                    ));
                }
                let phase = if existing.version == version {
                    ProbePhase::BeforeFirstTask
                } else {
                    ProbePhase::AfterUpdate
                };
                self.run_and_store(agent, version, phase).await
            }
            Ok(None) => {
                self.run_and_store(agent, version, ProbePhase::BeforeFirstTask)
                    .await
            }
            Err(error) => Err(ProbeBlocked::store_failed(
                agent,
                version,
                ProbePhase::BeforeFirstTask,
                &format!("stored probe report could not be read: {error}"),
            )),
        }
    }

    /// Re-check after an agent update.
    ///
    /// The previous verdict is removed before the probe starts, so sharing is
    /// blocked while the re-check runs and remains blocked if it fails,
    /// errors or cannot be stored.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the post-update report does not allow sharing.
    pub async fn after_update(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        let _guard = self.inner.lock.lock().await;
        if let Err(error) = self.clear_report(agent) {
            return Err(ProbeBlocked::store_failed(
                agent,
                version,
                ProbePhase::AfterUpdate,
                &format!("stored probe report could not be cleared: {error}"),
            ));
        }
        self.run_and_store(agent, version, ProbePhase::AfterUpdate)
            .await
    }

    /// Runs the probe again unconditionally and stores the new report.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the manual re-check does not allow sharing.
    pub async fn recheck(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        let _guard = self.inner.lock.lock().await;
        self.run_and_store(agent, version, ProbePhase::Manual).await
    }

    /// Whether sharing is currently allowed for `agent` at `version`.
    ///
    /// Reads the persisted report and checks the agent, version, probe version
    /// and allowed verdict. Any missing, stale, corrupt or unreadable report
    /// returns `false`.
    #[must_use]
    pub fn sharing_allowed(&self, agent: ProbeAgent, version: &str) -> bool {
        match self.load_report(agent) {
            Ok(Some(report)) => {
                report.probe_version == PROBE_VERSION
                    && report.agent == agent
                    && report.version == version
                    && report.allows_sharing()
            }
            _ => false,
        }
    }

    /// The currently stored report for `agent`, when readable.
    #[must_use]
    pub fn current_report(&self, agent: ProbeAgent) -> Option<ProbeReport> {
        self.load_report(agent).ok().flatten()
    }

    async fn run_and_store(
        &self,
        agent: ProbeAgent,
        version: &str,
        phase: ProbePhase,
    ) -> Result<ProbeReport, ProbeBlocked> {
        let layout = self.fresh_layout(agent);
        let request = ProbeRequest {
            agent,
            version: version.to_owned(),
            phase,
            layout: layout.clone(),
        };
        let result = self.inner.runner.run(&request).await;
        // The runner owns its workspace cleanup; remove the scratch root too in
        // case a runner failed before cleaning.
        let _ = fs::remove_dir_all(&layout.work_root);
        let mut report = match result {
            Ok(checks) => build_report(agent, version, phase, checks),
            Err(error) => runner_error_report(agent, version, phase, &error),
        };
        if let Err(error) = self.save_report(agent, &report) {
            report.verdict = ProbeVerdict::Blocked;
            if report.code == CODE_PASSED {
                CODE_STORE_FAILED.clone_into(&mut report.code);
            }
            return Err(ProbeBlocked::store_failed(
                agent,
                version,
                phase,
                &format!("stored probe report could not be written: {error}"),
            ));
        }
        if report.allows_sharing() {
            Ok(report)
        } else {
            Err(ProbeBlocked::from_report(report))
        }
    }

    fn fresh_layout(&self, agent: ProbeAgent) -> ProbeLayout {
        let seq = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = self.inner.config.work_dir.join(format!(
            "probe-{}-{}-{}-{seq}",
            agent.id(),
            std::process::id(),
            nanos
        ));
        ProbeLayout::new(
            root,
            self.inner.config.real_home.clone(),
            self.inner.config.sign_in_root.clone(),
        )
    }

    fn report_path(&self, agent: ProbeAgent) -> PathBuf {
        self.inner
            .config
            .store_dir
            .join(format!("{}.json", agent.id()))
    }

    fn load_report(&self, agent: ProbeAgent) -> Result<Option<ProbeReport>, ProbeStoreError> {
        let path = self.report_path(agent);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(ProbeStoreError::Io(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ProbeStoreError::Invalid(
                "stored report is not a regular file".to_owned(),
            ));
        }
        if metadata.len() > MAX_REPORT_BYTES {
            return Err(ProbeStoreError::Invalid(
                "stored report is larger than the cap".to_owned(),
            ));
        }
        let bytes = fs::read(&path)?;
        let report: ProbeReport = serde_json::from_slice(&bytes)
            .map_err(|error| ProbeStoreError::Invalid(format!("JSON: {error}")))?;
        if report.schema_version != PROBE_REPORT_SCHEMA {
            return Err(ProbeStoreError::Invalid(
                "stored report has an unknown schema version".to_owned(),
            ));
        }
        if report.agent != agent {
            return Err(ProbeStoreError::Invalid(
                "stored report is for another agent".to_owned(),
            ));
        }
        if !report.has_valid_checks() {
            return Err(ProbeStoreError::Invalid(
                "stored report checks do not match its verdict".to_owned(),
            ));
        }
        Ok(Some(report))
    }

    fn save_report(&self, agent: ProbeAgent, report: &ProbeReport) -> Result<(), ProbeStoreError> {
        fs::create_dir_all(&self.inner.config.store_dir)?;
        let path = self.report_path(agent);
        let bytes = serde_json::to_vec_pretty(report)
            .map_err(|error| ProbeStoreError::Invalid(format!("serialize: {error}")))?;
        let tmp = self.inner.config.store_dir.join(format!(
            ".{}.json.tmp-{}-{}-{}",
            agent.id(),
            std::process::id(),
            NEXT_RUN.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let result = (|| -> Result<(), ProbeStoreError> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            #[cfg(windows)]
            if path.exists() {
                fs::remove_file(&path)?;
            }
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    fn clear_report(&self, agent: ProbeAgent) -> Result<(), ProbeStoreError> {
        let path = self.report_path(agent);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ProbeStoreError::Io(error)),
        }
    }
}
