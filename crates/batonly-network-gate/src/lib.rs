//! The local network gate for boxed agents.
//!
//! A box can reach only one loopback TCP port: this gate. It accepts HTTPS
//! `CONNECT` tunnels to an exact allowlist of provider hostnames, port 443
//! only, resolving names outside the box and connecting only to public
//! unicast addresses. Before forwarding any tunnel byte it checks the client's
//! TLS `ClientHello` SNI against the exact `CONNECT` host. It never terminates
//! TLS, never inspects HTTP paths, headers or bodies, never stores or logs
//! sign-in material, and writes only metadata events.
//!
//! The production [`LocalGate`] binds `127.0.0.1` only. There is no fake
//! backend in non-test builds and no wildcard or IP-literal fallback.
//!
//! # Box interface types
//!
//! The gate exposes its own small set of box-facing types so callers can open
//! and close it without depending on anything else in the application:
//! [`NetworkGate`], [`AllowedHost`], [`GatePort`], [`GateError`] and [`Agent`].
//! They are defined in one small module and re-exported at the crate root.

mod host;
mod log;
mod net;
mod server;
mod sni;
pub mod x0;

pub use host::{
    ALLOWED_TUNNEL_PORT, HostError, MAX_HOST_LEN, normalize_host, parse_connect_target,
};
pub use log::{Decision, GateEvent, GateEventKind};
pub use net::{NonPublicReason, is_public_ip, non_public_reason};
pub use server::LocalGate;
pub use x0::{Agent, AllowedHost, GateError, GatePort, NetworkGate};

pub use batonly_sandbox::boxed::{CLAUDE_ALLOWED_HOSTS, CODEX_ALLOWED_HOSTS};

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
    fn local_gate_implements_the_shared_boxed_gate_with_close() {
        use batonly_sandbox::boxed::NetworkGate as BoxedGate;

        let gate = LocalGate::new();
        let hosts = vec!["api.example.com".to_owned()];
        let port = BoxedGate::open(&gate, &hosts).unwrap();
        assert_eq!(port.get(), gate.port().unwrap());
        assert_eq!(BoxedGate::open(&gate, &hosts).unwrap(), port);
        assert!(matches!(
            BoxedGate::open(&gate, &[]),
            Err(batonly_sandbox::boxed::BoxError::HostNotAllowed(_))
        ));
        assert!(matches!(
            BoxedGate::open(&gate, &["not a host".to_owned()]),
            Err(batonly_sandbox::boxed::BoxError::HostNotAllowed(_))
        ));
        BoxedGate::close(&gate).unwrap();
        assert!(gate.port().is_none());
    }

    #[test]
    fn claude_gate_allowlist_includes_platform_claude_and_statsig() {
        assert!(CLAUDE_ALLOWED_HOSTS.contains(&"platform.claude.com"));
        assert!(CLAUDE_ALLOWED_HOSTS.contains(&"statsig.anthropic.com"));
        assert!(
            allowed_hosts_for_agent(Agent::ClaudeCode)
                .iter()
                .any(|host| host.0 == "platform.claude.com")
        );
    }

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
