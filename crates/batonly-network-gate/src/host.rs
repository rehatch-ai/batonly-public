//! Hostname validation and `CONNECT` authority parsing.
//!
//! The gate never accepts wildcards, IP literals (including numeric forms
//! such as `127.1` or `2130706433`), local names, userinfo, paths, ports
//! other than 443, or non-ASCII hostnames. Only an exact, normalized DNS
//! name that is on the allowlist can proceed.

use std::fmt;
use std::net::IpAddr;

/// Longest accepted DNS hostname, in ASCII bytes, without a trailing dot.
pub const MAX_HOST_LEN: usize = 253;
/// The only TCP port the gate tunnels to.
pub const ALLOWED_TUNNEL_PORT: u16 = 443;

/// A refused hostname or `CONNECT` target with a stable machine reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostError {
    reason: &'static str,
    status: u16,
}

impl HostError {
    fn new(reason: &'static str, status: u16) -> Self {
        Self { reason, status }
    }

    fn bad_request(reason: &'static str) -> Self {
        Self::new(reason, 400)
    }

    fn forbidden(reason: &'static str) -> Self {
        Self::new(reason, 403)
    }

    /// Stable reason written to the metadata log and error response.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        self.reason
    }

    /// HTTP status the gate answers with.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason)
    }
}

impl std::error::Error for HostError {}

/// Returns a lower-case exact DNS hostname, or refuses it.
///
/// A single trailing dot (FQDN form) is accepted and removed. Everything
/// else that is not a plain ASCII DNS name is refused, including wildcards,
/// IPv4/IPv6 literals and numeric-looking names, reserved/local names,
/// single-label names, ports, userinfo, paths, brackets, whitespace, control
/// characters and Unicode.
///
/// # Errors
///
/// Returns a [`HostError`] naming the refusal reason.
pub fn normalize_host(raw: &str) -> Result<String, HostError> {
    if raw.is_empty() || raw.trim() != raw || !raw.is_ascii() {
        return Err(HostError::forbidden("invalid_host"));
    }
    if raw
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || matches!(b, b':' | b'@' | b'/' | b'\\' | b'[' | b']'))
    {
        return Err(HostError::forbidden("invalid_host"));
    }
    if raw.bytes().any(|b| matches!(b, b'*' | b'?')) {
        return Err(HostError::forbidden("wildcard_forbidden"));
    }

    let lower = raw.to_ascii_lowercase();
    let host = lower.strip_suffix('.').unwrap_or(&lower);
    if host.is_empty() || host.len() > MAX_HOST_LEN || host.contains("..") {
        return Err(HostError::forbidden("invalid_host"));
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        return Err(HostError::forbidden("invalid_host"));
    }
    if host.parse::<IpAddr>().is_ok() {
        return Err(HostError::forbidden("ip_literal_forbidden"));
    }
    if is_reserved_name(host) {
        return Err(HostError::forbidden("local_name_forbidden"));
    }

    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return Err(HostError::forbidden("single_label_forbidden"));
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !label.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            || !label.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        {
            return Err(HostError::forbidden("invalid_host"));
        }
    }
    if numeric_looking(&labels) {
        return Err(HostError::forbidden("ip_literal_forbidden"));
    }
    Ok(host.to_owned())
}

fn is_reserved_name(host: &str) -> bool {
    const RESERVED: &[&str] = &[
        "localhost",
        "localhost.localdomain",
        "metadata.google.internal",
        "metadata",
        "instance-data",
    ];
    const SUFFIXES: &[&str] = &[".localhost", ".local", ".internal", ".lan", ".home.arpa"];
    RESERVED.contains(&host) || SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
}

/// A numeric top-level label is never a real name; it is an IP form in
/// disguise (`127.1`, `0x7f.0.0.1`, and so on).
fn numeric_looking(labels: &[&str]) -> bool {
    let Some(last) = labels.last() else {
        return true;
    };
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    last.strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Parses a `CONNECT` target in authority form `host:port`.
///
/// Only port 443 is accepted; the host must pass [`normalize_host`].
///
/// # Errors
///
/// Returns a [`HostError`] naming the refusal reason and HTTP status.
pub fn parse_connect_target(target: &str) -> Result<(String, u16), HostError> {
    if target.is_empty()
        || target.trim() != target
        || !target.is_ascii()
        || target.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(HostError::bad_request("invalid_target"));
    }
    if target.bytes().filter(|b| *b == b':').count() != 1 {
        return Err(HostError::bad_request("invalid_target"));
    }
    let (raw_host, raw_port) = target
        .split_once(':')
        .ok_or_else(|| HostError::bad_request("invalid_target"))?;
    if raw_port.is_empty() || !raw_port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HostError::bad_request("invalid_port"));
    }
    let port: u32 = raw_port
        .parse()
        .map_err(|_| HostError::bad_request("invalid_port"))?;
    if port == 0 || port > u32::from(u16::MAX) {
        return Err(HostError::bad_request("invalid_port"));
    }
    let port = u16::try_from(port).map_err(|_| HostError::bad_request("invalid_port"))?;
    if port != ALLOWED_TUNNEL_PORT {
        return Err(HostError::forbidden("port_not_allowed"));
    }
    let host = normalize_host(raw_host)?;
    Ok((host, port))
}

/// Extracts a safe hostname and port for denial logging.
///
/// Returns empty strings/zero when the target is not a syntactically valid
/// authority with a valid exact hostname. Raw unparsed text is never logged.
pub(crate) fn parse_safe_authority(target: Option<&str>) -> (String, u16) {
    let Some(target) = target else {
        return (String::new(), 0);
    };
    if target.bytes().filter(|b| *b == b':').count() != 1 {
        return (String::new(), 0);
    }
    let Some((raw_host, raw_port)) = target.split_once(':') else {
        return (String::new(), 0);
    };
    if raw_port.is_empty() || !raw_port.bytes().all(|b| b.is_ascii_digit()) {
        return (String::new(), 0);
    }
    let Ok(port) = raw_port.parse::<u16>() else {
        return (String::new(), 0);
    };
    match normalize_host(raw_host) {
        Ok(host) => (host, port),
        Err(_) => (String::new(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exact_dns_names_and_normalizes_case_and_trailing_dot() {
        assert_eq!(
            normalize_host("api.anthropic.com").unwrap(),
            "api.anthropic.com"
        );
        assert_eq!(
            normalize_host("API.Anthropic.COM").unwrap(),
            "api.anthropic.com"
        );
        assert_eq!(
            normalize_host("api.anthropic.com.").unwrap(),
            "api.anthropic.com"
        );
        assert_eq!(
            normalize_host("a-b.example.co.uk").unwrap(),
            "a-b.example.co.uk"
        );
    }

    #[test]
    fn refuses_wildcards_ips_local_names_and_malformed_forms() {
        let cases = [
            ("*.anthropic.com", "wildcard_forbidden"),
            ("api.*.com", "wildcard_forbidden"),
            ("foo?.com", "wildcard_forbidden"),
            ("127.0.0.1", "ip_literal_forbidden"),
            ("1.2.3.4", "ip_literal_forbidden"),
            ("127.1", "ip_literal_forbidden"),
            ("2130706433", "single_label_forbidden"),
            ("example.0x7f", "ip_literal_forbidden"),
            ("localhost", "local_name_forbidden"),
            ("foo.localhost", "local_name_forbidden"),
            ("printer.local", "local_name_forbidden"),
            ("metadata.google.internal", "local_name_forbidden"),
            ("host.lan", "local_name_forbidden"),
            ("x.home.arpa", "local_name_forbidden"),
            ("single", "single_label_forbidden"),
            ("user@api.anthropic.com", "invalid_host"),
            ("api.anthropic.com/path", "invalid_host"),
            ("api.anthropic.com:443", "invalid_host"),
            ("api\\anthropic.com", "invalid_host"),
            ("[::1]", "invalid_host"),
            ("api..anthropic.com", "invalid_host"),
            ("-api.anthropic.com", "invalid_host"),
            ("api-.anthropic.com", "invalid_host"),
            ("api.anthropic.com ", "invalid_host"),
            ("api.anthropic.com\n", "invalid_host"),
            ("api.anthröpique.com", "invalid_host"),
            ("", "invalid_host"),
        ];
        for (raw, reason) in cases {
            let err = normalize_host(raw).unwrap_err();
            assert_eq!(err.reason(), reason, "{raw:?}");
            assert_eq!(err.status(), 403, "{raw:?}");
        }
    }

    #[test]
    fn refuses_overlong_names_and_labels() {
        let long_label = format!("{}.example.com", "a".repeat(64));
        assert_eq!(
            normalize_host(&long_label).unwrap_err().reason(),
            "invalid_host"
        );
        let long_name = format!(
            "{}.{}.{}.{}.{}.com",
            "a".repeat(50),
            "b".repeat(50),
            "c".repeat(50),
            "d".repeat(50),
            "e".repeat(50)
        );
        assert_eq!(
            normalize_host(&long_name).unwrap_err().reason(),
            "invalid_host"
        );
    }

    #[test]
    fn parses_connect_target_and_only_allows_port_443() {
        assert_eq!(
            parse_connect_target("API.anthropic.com:443").unwrap(),
            ("api.anthropic.com".to_owned(), 443)
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:80")
                .unwrap_err()
                .reason(),
            "port_not_allowed"
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:8443")
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com")
                .unwrap_err()
                .reason(),
            "invalid_target"
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:")
                .unwrap_err()
                .reason(),
            "invalid_port"
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:0")
                .unwrap_err()
                .reason(),
            "invalid_port"
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:65536")
                .unwrap_err()
                .reason(),
            "invalid_port"
        );
        assert_eq!(
            parse_connect_target("api.anthropic.com:abc")
                .unwrap_err()
                .reason(),
            "invalid_port"
        );
        assert_eq!(
            parse_connect_target("[::1]:443").unwrap_err().reason(),
            "invalid_target"
        );
        assert_eq!(
            parse_connect_target("127.0.0.1:443").unwrap_err().reason(),
            "ip_literal_forbidden"
        );
        assert_eq!(
            parse_connect_target("user@api.anthropic.com:443")
                .unwrap_err()
                .reason(),
            "invalid_host"
        );
    }

    #[test]
    fn safe_authority_logs_only_valid_host_and_port() {
        assert_eq!(
            parse_safe_authority(Some("Evil.example:80")),
            ("evil.example".to_owned(), 80)
        );
        assert_eq!(
            parse_safe_authority(Some("127.0.0.1:443")),
            (String::new(), 0)
        );
        assert_eq!(
            parse_safe_authority(Some("/secret/path")),
            (String::new(), 0)
        );
        assert_eq!(parse_safe_authority(None), (String::new(), 0));
    }
}
