//! The local network gate for boxed agents.
//!
//! A box can reach only one loopback TCP port: this gate. It accepts HTTPS
//! `CONNECT` tunnels to an exact allowlist of provider hostnames, port 443
//! only, resolving names outside the box and connecting only to public
//! unicast addresses. It never terminates TLS, never inspects HTTP paths,
//! headers or bodies, never stores or logs sign-in material, and writes only
//! metadata events.
//!
//! The production [`LocalGate`] binds `127.0.0.1` only. There is no fake
//! backend in non-test builds and no wildcard or IP-literal fallback.
//!
//! # X0 interfaces in this slice
//!
//! X0's shared interface crate is not merged yet. [`x0`] contains slice-local
//! stand-ins for the gate part of the box interfaces ([`NetworkGate`],
//! [`AllowedHost`], [`GatePort`], [`GateError`] and [`Agent`]). When X0 lands,
//! only those names need to be replaced by the shared ones; the gate
//! implementation and its tests stay the same.

mod host;
mod log;
mod net;
mod server;
pub mod x0;

pub use host::{
    ALLOWED_TUNNEL_PORT, HostError, MAX_HOST_LEN, normalize_host, parse_connect_target,
};
pub use log::{Decision, GateEvent, GateEventKind};
pub use net::{NonPublicReason, is_public_ip, non_public_reason};
pub use server::LocalGate;
pub use x0::{Agent, AllowedHost, GateError, GatePort, NetworkGate};

/// Provider hosts Claude Code may reach through the gate.
///
/// The exact hosts from the box allowlist; no wildcards. Add a host only
/// after recording why, and only if it is provider-owned.
pub const CLAUDE_ALLOWED_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "console.anthropic.com",
    "platform.claude.com",
    "claude.ai",
    "statsig.anthropic.com",
];

/// Provider hosts Codex may reach through the gate.
///
/// The exact hosts from the box allowlist; no wildcards. Add a host only
/// after recording why, and only if it is provider-owned.
pub const CODEX_ALLOWED_HOSTS: &[&str] = &["api.openai.com", "auth.openai.com", "chatgpt.com"];

/// Returns the exact provider host allowlist for `agent`.
#[must_use]
pub fn allowed_hosts_for_agent(agent: Agent) -> Vec<AllowedHost> {
    let hosts = match agent {
        Agent::ClaudeCode => CLAUDE_ALLOWED_HOSTS,
        Agent::Codex => CODEX_ALLOWED_HOSTS,
    };
    hosts.iter().map(|host| AllowedHost::new(*host)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_agent_allowlists_are_exact_and_valid() {
        let claude: Vec<String> = allowed_hosts_for_agent(Agent::ClaudeCode)
            .into_iter()
            .map(|host| host.0)
            .collect();
        assert_eq!(
            claude,
            vec![
                "api.anthropic.com",
                "console.anthropic.com",
                "platform.claude.com",
                "claude.ai",
                "statsig.anthropic.com"
            ]
        );
        let codex: Vec<String> = allowed_hosts_for_agent(Agent::Codex)
            .into_iter()
            .map(|host| host.0)
            .collect();
        assert_eq!(
            codex,
            vec!["api.openai.com", "auth.openai.com", "chatgpt.com"]
        );
        for host in claude.iter().chain(codex.iter()) {
            assert_eq!(normalize_host(host).unwrap(), *host);
            assert!(!host.contains('*'));
        }
    }
}
