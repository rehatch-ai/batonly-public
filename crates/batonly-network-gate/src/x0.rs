//! Gate-facing box interface types.
//!
//! This module defines the small interface the network gate exposes to the
//! rest of the application: allowed hosts in, a loopback port out, and a
//! clean close. The gate implementation depends only on these types, not on
//! any other box interface code.

use serde::{Deserialize, Serialize};

/// Which agent a box runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

/// A host the gate allows a box to reach.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AllowedHost(pub String);

impl AllowedHost {
    /// Builds an allowed host entry. Validation happens when a gate opens.
    #[must_use]
    pub fn new(host: impl Into<String>) -> Self {
        Self(host.into())
    }
}

/// The local port of a network gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GatePort(pub u16);

/// Errors from opening or closing a network gate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum GateError {
    /// An allowed host entry was not a valid exact hostname.
    #[error("invalid allowed host: {0}")]
    InvalidHost(String),
    /// The gate could not bind, start, stop or write its log.
    #[error("gate failed: {0}")]
    Failed(String),
}

/// A local gate that admits only the allowed hosts and closes cleanly.
///
/// [`open`](Self::open) starts the gate and [`close`](Self::close) stops the
/// listener and closes active connections after a run.
pub trait NetworkGate: Send + Sync {
    /// Starts (or reuses, for the same host set) the gate on `127.0.0.1` and
    /// returns the loopback port boxes use as their HTTPS proxy.
    ///
    /// # Errors
    ///
    /// The allowlist is empty or contains an invalid host, or the gate could
    /// not bind or start.
    fn open(&self, allowed_hosts: &[AllowedHost]) -> Result<GatePort, GateError>;

    /// Stops the gate, closes active connections and releases its listener.
    ///
    /// # Errors
    ///
    /// The gate worker did not stop cleanly.
    fn close(&self) -> Result<(), GateError>;
}
