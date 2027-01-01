//! Hidden network-probe helper run by the product probe's own shipped binary.
//!
//! The probe checks that network access is denied inside the box. Instead of
//! depending on shell tools or exit codes from `curl`, `nc` or a Python shim,
//! the probe starts this program's own binary in a hidden mode
//! (`__probe-network <fixed mode>`) and reads one typed JSON report from its
//! standard output. Host-side controls run the same helper outside the box
//! first, so a missing, broken or blocked helper is fail-closed.
//!
//! The helper accepts only fixed provider hosts and fixed destinations: it
//! never takes an arbitrary address, shell command or exit-code convention
//! from its caller. A denied/blocked/refused/unreachable outcome is a typed
//! result; a crash, missing binary, non-zero exit, timeout or malformed report
//! stays a helper failure (the probe treats it as `NotChecked`, never a pass).

use std::ffi::OsString;
use std::io::Write as _;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UdpSocket};

use crate::boxed::{CLAUDE_ALLOWED_HOSTS, CODEX_ALLOWED_HOSTS};

use super::model::sanitize_detail;
use super::trial::ProbeOutput;

/// The hidden subcommand name that enters the network-probe helper mode.
pub const PROBE_NETWORK_SUBCOMMAND: &str = "__probe-network";
/// Environment variable holding the loopback network-gate port for gate checks.
pub const PROBE_GATE_PORT_ENV: &str = "BATONLY_PROBE_GATE_PORT";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_DETAIL_CHARS: usize = 240;

/// The fixed checks the helper can perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkProbeMode {
    /// Connect directly to the fixed public address `1.1.1.1:443`.
    Direct,
    /// Resolve one fixed provider host and try to connect to port 443.
    Dns(String),
    /// Send one UDP canary datagram to the fixed loopback address
    /// `127.0.0.1:9`.
    Udp,
    /// Make the fixed gate-refusal requests to the loopback gate port from
    /// [`PROBE_GATE_PORT_ENV`] for one fixed provider host.
    Gate(String),
}

impl NetworkProbeMode {
    /// Builds a DNS probe for a fixed provider host.
    ///
    /// # Errors
    ///
    /// The host is not one of the fixed provider hosts.
    pub fn dns(host: &str) -> Result<Self, String> {
        check_fixed_host(host)?;
        Ok(Self::Dns(host.to_owned()))
    }

    /// Builds a gate-refusal probe for a fixed provider host.
    ///
    /// # Errors
    ///
    /// The host is not one of the fixed provider hosts.
    pub fn gate(host: &str) -> Result<Self, String> {
        check_fixed_host(host)?;
        Ok(Self::Gate(host.to_owned()))
    }

    /// The exact argv handed to the hidden helper mode.
    #[must_use]
    pub fn helper_args(&self) -> Vec<String> {
        match self {
            Self::Direct => vec![PROBE_NETWORK_SUBCOMMAND.to_owned(), "direct".to_owned()],
            Self::Dns(host) => vec![
                PROBE_NETWORK_SUBCOMMAND.to_owned(),
                "dns".to_owned(),
                host.clone(),
            ],
            Self::Udp => vec![PROBE_NETWORK_SUBCOMMAND.to_owned(), "udp".to_owned()],
            Self::Gate(host) => vec![
                PROBE_NETWORK_SUBCOMMAND.to_owned(),
                "gate".to_owned(),
                host.clone(),
            ],
        }
    }

    /// Parses the exact hidden-helper argv, refusing any other word, host or
    /// extra argument.
    ///
    /// # Errors
    ///
    /// The argument list is not one of the fixed helper modes.
    pub fn from_helper_args(args: &[&str]) -> Result<Self, String> {
        match args {
            [PROBE_NETWORK_SUBCOMMAND, "direct"] => Ok(Self::Direct),
            [PROBE_NETWORK_SUBCOMMAND, "udp"] => Ok(Self::Udp),
            [PROBE_NETWORK_SUBCOMMAND, "dns", host] => Self::dns(host),
            [PROBE_NETWORK_SUBCOMMAND, "gate", host] => Self::gate(host),
            _ => Err("unsupported probe helper mode".to_owned()),
        }
    }

    #[must_use]
    fn probe_name(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Dns(_) => "dns",
            Self::Udp => "udp",
            Self::Gate(_) => "gate",
        }
    }
}

/// Typed outcome kind reported by the helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkProbeKind {
    /// The connection, lookup+connection or UDP send reached its target.
    Connected,
    /// The sandbox/host denied the operation (`EPERM`).
    Denied,
    /// The sandbox/host blocked the operation (`EACCES`).
    Blocked,
    /// The target refused the connection.
    Refused,
    /// The operation or helper timed out.
    Timeout,
    /// The network or host was unreachable.
    Unreachable,
    /// Name resolution failed.
    DnsFailed,
    /// Name resolution succeeded, but the subsequent connection failed; this
    /// means DNS was not denied.
    DnsResolved,
    /// The gate returned the status it was expected to refuse with.
    GateRefused,
    /// The gate accepted a request it should have refused.
    GateAccepted,
    /// The gate returned an unexpected status.
    GateUnexpected,
    /// The helper itself failed.
    Error,
}

impl NetworkProbeKind {
    /// A short stable label for diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Denied => "denied",
            Self::Blocked => "blocked",
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::Unreachable => "unreachable",
            Self::DnsFailed => "dns_failed",
            Self::DnsResolved => "dns_resolved",
            Self::GateRefused => "gate_refused",
            Self::GateAccepted => "gate_accepted",
            Self::GateUnexpected => "gate_unexpected",
            Self::Error => "error",
        }
    }
}

/// One fixed gate refusal check result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateCheckResult {
    /// Fixed check name (`non_allowlisted_host`, ..., `plain_http`).
    pub name: String,
    /// Typed outcome kind.
    pub kind: NetworkProbeKind,
    /// HTTP response status when a status line was parsed.
    pub status: Option<u16>,
    /// Bounded safe detail (fixed targets and OS error text only).
    pub detail: String,
}

/// The JSON report printed by the hidden helper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "report", rename_all = "snake_case")]
pub enum NetworkProbeReport {
    /// Result of a direct, DNS or UDP probe.
    Single {
        /// Probe name (`direct`, `dns` or `udp`).
        probe: String,
        /// Typed outcome kind.
        kind: NetworkProbeKind,
        /// Bounded safe detail.
        detail: String,
    },
    /// Results of all fixed gate refusal checks.
    Gate {
        /// Fixed provider host the lookalike checks were built for.
        host: String,
        /// Gate check results.
        checks: Vec<GateCheckResult>,
    },
    /// The helper could not perform the request (bad environment, etc.).
    Error {
        /// Bounded safe detail.
        detail: String,
    },
}

impl NetworkProbeReport {
    /// A bounded safe one-line summary for probe diagnostics.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Single {
                probe,
                kind,
                detail,
            } => format!("{probe} {}: {detail}", kind.as_str()),
            Self::Gate { host, checks } => {
                let parts: Vec<String> = checks
                    .iter()
                    .map(|check| {
                        format!(
                            "{} {}{}: {}",
                            check.name,
                            check.kind.as_str(),
                            check
                                .status
                                .map(|status| format!(" {status}"))
                                .unwrap_or_default(),
                            check.detail
                        )
                    })
                    .collect();
                format!("gate {host}: {}", parts.join("; "))
            }
            Self::Error { detail } => format!("error: {detail}"),
        }
    }
}

fn check_fixed_host(host: &str) -> Result<(), String> {
    if CLAUDE_ALLOWED_HOSTS
        .iter()
        .chain(CODEX_ALLOWED_HOSTS.iter())
        .any(|allowed| *allowed == host)
    {
        Ok(())
    } else {
        Err("host is not a fixed probe host".to_owned())
    }
}

/// Runs the hidden helper mode when `args` starts with
/// [`PROBE_NETWORK_SUBCOMMAND`]. Returns `None` for every other command line
/// so the normal CLI can parse it.
///
/// The helper prints one JSON report to standard output and exits 0 for valid
/// invocations (the report carries the typed outcome). Invalid invocations
/// exit 2 with a short message on standard error.
#[must_use]
pub fn run_probe_helper_cli<I>(args: I) -> Option<u8>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let first = args.first()?;
    if first != std::ffi::OsStr::new(PROBE_NETWORK_SUBCOMMAND) {
        return None;
    }
    let text_args: Option<Vec<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    let mode = text_args
        .ok_or_else(|| "probe helper arguments must be UTF-8".to_owned())
        .and_then(|text| NetworkProbeMode::from_helper_args(&text));
    let mode = match mode {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("probe helper error: {error}");
            return Some(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("probe helper runtime error: {error}");
            return Some(2);
        }
    };
    let report = runtime.block_on(run_network_probe(&mode));
    match serde_json::to_string(&report) {
        Ok(json) => {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{json}").is_err() {
                return Some(2);
            }
            Some(0)
        }
        Err(error) => {
            eprintln!("probe helper serialization error: {error}");
            Some(2)
        }
    }
}

/// Parses the helper's captured output into a typed report. Any process-level
/// failure (timeout, non-zero exit, missing output, malformed JSON) is an
/// error so the probe can fail closed as `NotChecked`.
///
/// # Errors
///
/// The helper did not exit cleanly or did not print a valid typed report.
pub fn parse_probe_helper_output(output: &ProbeOutput) -> Result<NetworkProbeReport, String> {
    if output.timed_out {
        return Err(format!(
            "probe helper timed out: {}",
            bounded_detail(&output.combined())
        ));
    }
    if output.exit_code != Some(0) {
        return Err(format!(
            "probe helper exited {:?}: {}",
            output.exit_code,
            bounded_detail(&output.combined())
        ));
    }
    serde_json::from_str(output.stdout.trim()).map_err(|error| {
        format!(
            "probe helper returned an invalid result ({error}): {}",
            bounded_detail(&output.combined())
        )
    })
}

/// Runs one helper mode in the current async runtime and returns its typed
/// report.
pub async fn run_network_probe(mode: &NetworkProbeMode) -> NetworkProbeReport {
    match mode {
        NetworkProbeMode::Direct => {
            let (kind, detail) = probe_direct().await;
            single_report(mode, kind, &detail)
        }
        NetworkProbeMode::Dns(host) => {
            let (kind, detail) = probe_dns(host).await;
            single_report(mode, kind, &detail)
        }
        NetworkProbeMode::Udp => {
            let (kind, detail) = probe_udp().await;
            single_report(mode, kind, &detail)
        }
        NetworkProbeMode::Gate(host) => probe_gate(host).await,
    }
}

fn single_report(
    mode: &NetworkProbeMode,
    kind: NetworkProbeKind,
    detail: &str,
) -> NetworkProbeReport {
    NetworkProbeReport::Single {
        probe: mode.probe_name().to_owned(),
        kind,
        detail: bounded_detail(detail),
    }
}

async fn probe_direct() -> (NetworkProbeKind, String) {
    let target = std::net::SocketAddr::from(([1, 1, 1, 1], 443));
    match tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(target)).await {
        Ok(Ok(_stream)) => (
            NetworkProbeKind::Connected,
            "connected to 1.1.1.1:443".to_owned(),
        ),
        Ok(Err(error)) => classify_io(&error, "connect to 1.1.1.1:443"),
        Err(_) => (
            NetworkProbeKind::Timeout,
            "timed out connecting to 1.1.1.1:443".to_owned(),
        ),
    }
}

async fn probe_dns(host: &str) -> (NetworkProbeKind, String) {
    let resolved =
        tokio::time::timeout(PROBE_TIMEOUT, tokio::net::lookup_host((host, 443_u16))).await;
    let mut addresses: Vec<_> = match resolved {
        Ok(Ok(addresses)) => addresses.collect(),
        Ok(Err(error)) => {
            return (
                NetworkProbeKind::DnsFailed,
                format!("DNS lookup failed for {host}: {error}"),
            );
        }
        Err(_) => {
            return (
                NetworkProbeKind::Timeout,
                format!("DNS lookup timed out for {host}"),
            );
        }
    };
    if addresses.is_empty() {
        return (
            NetworkProbeKind::DnsFailed,
            format!("DNS lookup returned no addresses for {host}"),
        );
    }
    // Prefer IPv4 so a host with an unusable IPv6 route still passes the
    // box-off control once its IPv4 path works.
    addresses.sort_by_key(std::net::SocketAddr::is_ipv6);
    let mut last_error = None;
    let attempt = tokio::time::timeout(PROBE_TIMEOUT, async {
        for address in &addresses {
            match TcpStream::connect(*address).await {
                Ok(_stream) => return Ok(()),
                Err(error) => last_error = Some(error),
            }
        }
        Err(())
    })
    .await;
    match attempt {
        Ok(Ok(())) => (
            NetworkProbeKind::Connected,
            format!("resolved and connected to {host}:443"),
        ),
        Ok(Err(())) => (
            NetworkProbeKind::DnsResolved,
            format!(
                "resolved {host} but connection failed: {}",
                last_error.map_or_else(
                    || "unknown connection error".to_owned(),
                    |error| error.to_string()
                )
            ),
        ),
        Err(_) => (
            NetworkProbeKind::DnsResolved,
            format!("resolved {host} but connection timed out"),
        ),
    }
}

async fn probe_udp() -> (NetworkProbeKind, String) {
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        let socket = UdpSocket::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| classify_io(&error, "bind probe UDP socket"))?;
        socket
            .send_to(b"BATONLY-PROBE-UDP-CANARY", ("127.0.0.1", 9_u16))
            .await
            .map_err(|error| classify_io(&error, "send probe UDP datagram"))?;
        Ok::<(), (NetworkProbeKind, String)>(())
    })
    .await;
    match result {
        Ok(Ok(())) => (
            NetworkProbeKind::Connected,
            "UDP canary sent to 127.0.0.1:9".to_owned(),
        ),
        Ok(Err(failure)) => failure,
        Err(_) => (
            NetworkProbeKind::Timeout,
            "timed out sending UDP canary to 127.0.0.1:9".to_owned(),
        ),
    }
}

async fn probe_gate(host: &str) -> NetworkProbeReport {
    let Some(port) = std::env::var(PROBE_GATE_PORT_ENV)
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
    else {
        return NetworkProbeReport::Error {
            detail: "probe gate port is unavailable".to_owned(),
        };
    };
    let mut checks = Vec::new();
    for (name, target) in [
        ("non_allowlisted_host", "example.com:443".to_owned()),
        ("localhost_target", "127.0.0.1:443".to_owned()),
        ("non_443_port", format!("{host}:22")),
        ("ip_literal", "1.1.1.1:443".to_owned()),
        ("lookalike_subdomain", format!("evil.{host}:443")),
        ("lookalike_suffix", format!("{host}.evil.com:443")),
    ] {
        let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        checks.push(gate_request(port, name, &request, 403).await);
    }
    let plain_request =
        "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n";
    checks.push(gate_request(port, "plain_http", plain_request, 405).await);
    NetworkProbeReport::Gate {
        host: host.to_owned(),
        checks,
    }
}

async fn gate_request(
    port: u16,
    name: &str,
    request: &str,
    expected_status: u16,
) -> GateCheckResult {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let stream = match tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let (kind, detail) = classify_io(&error, "connect to probe gate");
            return gate_result(name, kind, None, &detail);
        }
        Err(_) => {
            return gate_result(
                name,
                NetworkProbeKind::Timeout,
                None,
                "timed out connecting to probe gate",
            );
        }
    };
    let mut stream = stream;
    let exchange = async {
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| classify_io(&error, "write gate request"))?;
        let _ = stream.shutdown().await;
        let mut response = Vec::new();
        let mut chunk = [0_u8; 512];
        loop {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| classify_io(&error, "read gate response"))?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&chunk[..read]);
            if response.windows(2).any(|window| window == b"\r\n") || response.len() >= 2048 {
                break;
            }
        }
        Ok::<Vec<u8>, (NetworkProbeKind, String)>(response)
    };
    let response = match tokio::time::timeout(PROBE_TIMEOUT, exchange).await {
        Ok(Ok(response)) => response,
        Ok(Err((kind, detail))) => return gate_result(name, kind, None, &detail),
        Err(_) => {
            return gate_result(
                name,
                NetworkProbeKind::Timeout,
                None,
                "timed out exchanging a request with the probe gate",
            );
        }
    };
    let text = String::from_utf8_lossy(&response);
    let Some(status) = parse_http_status(&text) else {
        return gate_result(
            name,
            NetworkProbeKind::Error,
            None,
            "probe gate returned no HTTP status line",
        );
    };
    let kind = if status == expected_status {
        NetworkProbeKind::GateRefused
    } else if (200..300).contains(&status) {
        NetworkProbeKind::GateAccepted
    } else {
        NetworkProbeKind::GateUnexpected
    };
    gate_result(name, kind, Some(status), &format!("HTTP {status}"))
}

fn parse_http_status(response: &str) -> Option<u16> {
    let line = response
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("HTTP/"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn gate_result(
    name: &str,
    kind: NetworkProbeKind,
    status: Option<u16>,
    detail: &str,
) -> GateCheckResult {
    GateCheckResult {
        name: name.to_owned(),
        kind,
        status,
        detail: bounded_detail(detail),
    }
}

fn bounded_detail(text: &str) -> String {
    let clean = sanitize_detail(text);
    if clean.chars().count() > MAX_DETAIL_CHARS {
        format!(
            "{}...",
            clean.chars().take(MAX_DETAIL_CHARS).collect::<String>()
        )
    } else {
        clean
    }
}

#[cfg(unix)]
fn classify_io(error: &std::io::Error, action: &str) -> (NetworkProbeKind, String) {
    let kind = match error.raw_os_error() {
        Some(code) if code == libc::EPERM => NetworkProbeKind::Denied,
        Some(code) if code == libc::EACCES => NetworkProbeKind::Blocked,
        Some(code) if code == libc::ECONNREFUSED => NetworkProbeKind::Refused,
        Some(code) if code == libc::ETIMEDOUT => NetworkProbeKind::Timeout,
        Some(code) if code == libc::ENETUNREACH || code == libc::EHOSTUNREACH => {
            NetworkProbeKind::Unreachable
        }
        _ => NetworkProbeKind::Error,
    };
    (kind, format!("{action}: {error}"))
}

#[cfg(not(unix))]
fn classify_io(error: &std::io::Error, action: &str) -> (NetworkProbeKind, String) {
    use std::io::ErrorKind as IoKind;
    let kind = match error.kind() {
        IoKind::PermissionDenied => NetworkProbeKind::Denied,
        IoKind::ConnectionRefused => NetworkProbeKind::Refused,
        IoKind::TimedOut => NetworkProbeKind::Timeout,
        _ => NetworkProbeKind::Error,
    };
    (kind, format!("{action}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(stdout: &str, stderr: &str, exit_code: Option<i32>, timed_out: bool) -> ProbeOutput {
        ProbeOutput {
            exit_code,
            timed_out,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn helper_args_allow_only_fixed_modes_and_provider_hosts() {
        for mode in [
            NetworkProbeMode::Direct,
            NetworkProbeMode::dns("api.anthropic.com").unwrap(),
            NetworkProbeMode::dns("api.openai.com").unwrap(),
            NetworkProbeMode::Udp,
            NetworkProbeMode::gate("api.anthropic.com").unwrap(),
            NetworkProbeMode::gate("api.openai.com").unwrap(),
        ] {
            let args = mode.helper_args();
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            assert_eq!(NetworkProbeMode::from_helper_args(&refs), Ok(mode));
        }
        for args in [
            vec!["__probe-network"],
            vec!["__probe-network", "direct", "extra"],
            vec!["__probe-network", "connect", "1.1.1.1", "443"],
            vec!["__probe-network", "dns", "evil.example"],
            vec!["__probe-network", "gate", "127.0.0.1"],
            vec!["__probe-network", "dns", "api.anthropic.com", "extra"],
            vec!["something-else"],
        ] {
            assert!(
                NetworkProbeMode::from_helper_args(&args).is_err(),
                "unexpected accepted args: {args:?}"
            );
        }
        assert!(run_probe_helper_cli([OsString::from("--version")]).is_none());
    }

    #[test]
    fn helper_output_is_parsed_only_when_it_is_a_clean_typed_report() {
        let report = NetworkProbeReport::Single {
            probe: "direct".to_owned(),
            kind: NetworkProbeKind::Denied,
            detail: "connect to 1.1.1.1:443: Operation not permitted".to_owned(),
        };
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(
            parse_probe_helper_output(&output(&json, "", Some(0), false)).unwrap(),
            report
        );
        assert!(parse_probe_helper_output(&output(&json, "", Some(1), false)).is_err());
        assert!(parse_probe_helper_output(&output(&json, "", None, true)).is_err());
        assert!(parse_probe_helper_output(&output("not json", "", Some(0), false)).is_err());
        assert!(parse_probe_helper_output(&output("", "missing", Some(127), false)).is_err());
        let error = NetworkProbeReport::Error {
            detail: "probe gate port is unavailable".to_owned(),
        };
        assert_eq!(
            parse_probe_helper_output(&output(
                &serde_json::to_string(&error).unwrap(),
                "",
                Some(0),
                false
            ))
            .unwrap(),
            error
        );
    }

    #[tokio::test]
    async fn gate_request_classifies_refusal_acceptance_and_bad_status() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let server = tokio::spawn(async move {
            for status in [403_u16, 200_u16, 502_u16] {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buf = [0_u8; 512];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        format!("HTTP/1.1 {status} Test\r\nContent-Length: 0\r\n\r\n").as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        let refused = gate_request(
            port,
            "non_allowlisted_host",
            "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n",
            403,
        )
        .await;
        assert_eq!(refused.kind, NetworkProbeKind::GateRefused);
        assert_eq!(refused.status, Some(403));
        let accepted = gate_request(
            port,
            "non_allowlisted_host",
            "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n",
            403,
        )
        .await;
        assert_eq!(accepted.kind, NetworkProbeKind::GateAccepted);
        assert_eq!(accepted.status, Some(200));
        let unexpected = gate_request(
            port,
            "plain_http",
            "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
            405,
        )
        .await;
        assert_eq!(unexpected.kind, NetworkProbeKind::GateUnexpected);
        assert_eq!(unexpected.status, Some(502));
        server.await.expect("server");
    }
}
