//! Scripted probe runner for tests.
//!
//! Compiled only in test builds (`cfg(test)` or debug assertions): a release
//! build has no fake probe runner.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;

use super::model::{
    PROBE_PLAN, ProbeAgent, ProbeCheckResult, ProbeCheckStatus, ProbeError, ProbeRequest,
    ProbeRunner,
};

/// One scripted answer for [`FakeProbeRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeScript {
    /// Every required check passes and recorded checks are recorded.
    Pass,
    /// One check fails, every other required check passes.
    Fail(String),
    /// One check is not checked, every other required check passes.
    NotChecked(String),
    /// The runner returns an error.
    Error(String),
    /// The runner returns exactly these outcomes.
    Custom(Vec<ProbeCheckResult>),
}

/// A probe runner that records calls and returns scripted outcomes.
#[derive(Debug)]
pub struct FakeProbeRunner {
    default: FakeScript,
    queue: Mutex<VecDeque<FakeScript>>,
    calls: Mutex<Vec<ProbeRequest>>,
}

impl FakeProbeRunner {
    /// A fake that always answers with `default`.
    #[must_use]
    pub fn new(default: FakeScript) -> Self {
        Self {
            default,
            queue: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// A fake where every required check passes.
    #[must_use]
    pub fn passing() -> Self {
        Self::new(FakeScript::Pass)
    }

    /// A fake where one required check fails.
    #[must_use]
    pub fn failing(code: &str) -> Self {
        Self::new(FakeScript::Fail(code.to_owned()))
    }

    /// A fake where one required check is not checked.
    #[must_use]
    pub fn not_checked(code: &str) -> Self {
        Self::new(FakeScript::NotChecked(code.to_owned()))
    }

    /// A fake whose runner returns an error.
    #[must_use]
    pub fn error(message: &str) -> Self {
        Self::new(FakeScript::Error(message.to_owned()))
    }

    /// Queues a script used for the next run before falling back to the
    /// default.
    pub fn push(&self, script: FakeScript) {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(script);
    }

    /// All requests seen so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<ProbeRequest> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How many times the runner was called.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl ProbeRunner for FakeProbeRunner {
    async fn run(&self, request: &ProbeRequest) -> Result<Vec<ProbeCheckResult>, ProbeError> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        let script = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| self.default.clone());
        match script {
            FakeScript::Pass => Ok(pass_outcomes()),
            FakeScript::Fail(code) => Ok(outcomes_with(
                &code,
                ProbeCheckStatus::Fail,
                "fake check failure",
            )),
            FakeScript::NotChecked(code) => Ok(outcomes_with(
                &code,
                ProbeCheckStatus::NotChecked,
                "fake check not run",
            )),
            FakeScript::Error(message) => Err(ProbeError::Runner(message)),
            FakeScript::Custom(outcomes) => Ok(outcomes),
        }
    }
}

fn pass_outcomes() -> Vec<ProbeCheckResult> {
    PROBE_PLAN
        .iter()
        .map(|spec| {
            if spec.required {
                ProbeCheckResult::pass(spec.code, "fake pass")
            } else {
                ProbeCheckResult::recorded(spec.code, "fake recorded")
            }
        })
        .collect()
}

fn outcomes_with(code: &str, status: ProbeCheckStatus, detail: &str) -> Vec<ProbeCheckResult> {
    PROBE_PLAN
        .iter()
        .map(|spec| {
            if !spec.required {
                ProbeCheckResult::recorded(spec.code, "fake recorded")
            } else if spec.code == code {
                ProbeCheckResult::outcome(spec.code, status, detail)
            } else {
                ProbeCheckResult::pass(spec.code, "fake pass")
            }
        })
        .collect()
}

impl FakeProbeRunner {
    /// The agent of every recorded call, for convenience in tests.
    #[must_use]
    pub fn agents(&self) -> Vec<ProbeAgent> {
        self.calls()
            .into_iter()
            .map(|request| request.agent)
            .collect()
    }
}
