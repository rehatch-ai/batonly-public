//! Slice-local stand-ins for the box interfaces (X0).
//!
//! X0's shared interface crate is not merged yet. This module mirrors the
//! gate part of the planned interfaces so the production local gate can be
//! built now: allowed hosts in, a loopback port out, and a clean close. When
//! X0 lands, these names are replaced by its shared definitions; the gate
//! implementation does not depend on anything else from this module.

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

/// Opens a local gate that admits only the allowed hosts and closes it.
///
/// X2 needs a clean teardown after every run, so this slice adds [`close`]
/// beside the X0 draft's `open`.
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
