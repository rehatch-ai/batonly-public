//! The loopback `CONNECT` gate server.
//!
//! One accept loop runs on a dedicated thread with a single-threaded Tokio
//! runtime. It binds `127.0.0.1` only, accepts only `CONNECT host:443` to an
//! exact allowlisted host, resolves the host on the host side, refuses any
//! non-public resolved address, connects to that numeric address on 443, and
//! then requires the client's initial TLS `ClientHello` SNI to equal that exact
//! host before copying any bytes. The copy itself is otherwise opaque.

use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::host::{
    ALLOWED_TUNNEL_PORT, normalize_host, parse_connect_target, parse_safe_authority,
};
use crate::log::{Decision, GateEvent, GateEventKind, GateLog, Record};
use crate::net::{Net, SystemNet, is_public_ip};
use crate::sni::read_client_hello;
use crate::x0::{AllowedHost, GateError, GatePort, NetworkGate};

const MAX_HEADER_BYTES: usize = 16_384;
const MAX_UPLOAD_CHUNK: usize = 4096;
const MAX_ADDRESSES_TO_TRY: usize = 16;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const CLIENT_HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CLIENT_HELLO_BYTES: usize = 65_536;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Timing and buffer settings; tests shorten the timeouts.
#[derive(Clone, Debug)]
pub(crate) struct GateConfig {
    pub port: u16,
    pub max_header_bytes: usize,
    pub header_timeout: Duration,
    pub client_hello_timeout: Duration,
    pub resolve_timeout: Duration,
    pub connect_timeout: Duration,
    pub shutdown_grace: Duration,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            port: 0,
            max_header_bytes: MAX_HEADER_BYTES,
            header_timeout: HEADER_TIMEOUT,
            client_hello_timeout: CLIENT_HELLO_TIMEOUT,
            resolve_timeout: RESOLVE_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
            shutdown_grace: SHUTDOWN_GRACE,
        }
    }
}

struct Shared {
    allowlist: BTreeSet<String>,
    log: Arc<GateLog>,
    net: Arc<dyn Net>,
    config: GateConfig,
}

/// The production local gate: binds loopback, owns one running server.
pub struct LocalGate {
    inner: Mutex<Inner>,
    log: Arc<GateLog>,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
}

struct Running {
    port: u16,
    allowlist: BTreeSet<String>,
    stop: watch::Sender<bool>,
    join: Option<JoinHandle<()>>,
}

impl Running {
    fn stop(mut self) -> Result<(), GateError> {
        let _ = self.stop.send(true);
        if let Some(join) = self.join.take() {
            join.join()
                .map_err(|_| GateError::Failed("gate worker stopped unexpectedly".to_owned()))?;
        }
        Ok(())
    }
}

impl Default for LocalGate {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalGate {
    /// Creates a gate with an in-memory metadata log.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            log: Arc::new(GateLog::memory()),
        }
    }

    /// Creates a gate that also appends metadata-only JSONL to `path`
    /// (owner-only permissions on Unix, parent folders created).
    ///
    /// # Errors
    ///
    /// The log file or its parent folder could not be created.
    pub fn with_log(path: impl Into<PathBuf>) -> Result<Self, GateError> {
        let log = GateLog::file(path.into())
            .map_err(|exc| GateError::Failed(format!("log file: {exc}")))?;
        Ok(Self {
            inner: Mutex::new(Inner::default()),
            log: Arc::new(log),
        })
    }

    /// Returns the loopback port while the gate is open.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        lock(&self.inner)
            .running
            .as_ref()
            .map(|running| running.port)
    }

    /// Returns the metadata events kept in memory for this run.
    #[must_use]
    pub fn events(&self) -> Vec<GateEvent> {
        self.log.events()
    }

    /// Returns the refused events kept in memory (for the R2 record).
    #[must_use]
    pub fn refusals(&self) -> Vec<GateEvent> {
        self.log.refusals()
    }

    /// Returns the distinct valid host names refused in this run (for R2).
    #[must_use]
    pub fn refused_hosts(&self) -> Vec<String> {
        self.log.refused_hosts()
    }

    /// Stops the gate, closes active connections and releases its listener.
    ///
    /// # Errors
    ///
    /// The gate worker thread stopped unexpectedly.
    pub fn stop(&self) -> Result<(), GateError> {
        let running = lock(&self.inner).running.take();
        match running {
            Some(running) => running.stop(),
            None => Ok(()),
        }
    }
}

impl NetworkGate for LocalGate {
    fn open(&self, allowed_hosts: &[AllowedHost]) -> Result<GatePort, GateError> {
        let allowlist = normalize_allowlist(allowed_hosts)?;
        let mut inner = lock(&self.inner);
        if let Some(running) = &inner.running {
            if !running.join.as_ref().is_some_and(JoinHandle::is_finished) {
                if running.allowlist == allowlist {
                    return Ok(GatePort(running.port));
                }
                return Err(GateError::Failed(
                    "gate is already open for a different host allowlist".to_owned(),
                ));
            }
            if let Some(finished) = inner.running.take() {
                let _ = finished.stop();
            }
        }
        self.log.clear();
        let running = start_server(
            allowlist,
            Arc::clone(&self.log),
            GateConfig::default(),
            Arc::new(SystemNet),
        )?;
        let port = running.port;
        inner.running = Some(running);
        Ok(GatePort(port))
    }

    fn close(&self) -> Result<(), GateError> {
        self.stop()
    }
}

impl Drop for LocalGate {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl batonly_sandbox::boxed::NetworkGate for LocalGate {
    fn open(
        &self,
        allowed_hosts: &[String],
    ) -> Result<batonly_sandbox::boxed::GatePort, batonly_sandbox::boxed::BoxError> {
        let hosts: Vec<AllowedHost> = allowed_hosts
            .iter()
            .cloned()
            .map(AllowedHost::new)
            .collect();
        match <Self as crate::x0::NetworkGate>::open(self, &hosts) {
            Ok(GatePort(port)) => batonly_sandbox::boxed::GatePort::new(port),
            Err(GateError::InvalidHost(host)) => {
                Err(batonly_sandbox::boxed::BoxError::HostNotAllowed(host))
            }
            Err(GateError::Failed(reason)) => Err(batonly_sandbox::boxed::BoxError::Gate(reason)),
        }
    }

    fn close(&self) -> Result<(), batonly_sandbox::boxed::BoxError> {
        <Self as crate::x0::NetworkGate>::close(self)
            .map_err(|error| batonly_sandbox::boxed::BoxError::Gate(error.to_string()))
    }
}

fn normalize_allowlist(allowed_hosts: &[AllowedHost]) -> Result<BTreeSet<String>, GateError> {
    if allowed_hosts.is_empty() {
        return Err(GateError::InvalidHost("empty allowlist".to_owned()));
    }
    let mut allowlist = BTreeSet::new();
    for allowed in allowed_hosts {
        let host = normalize_host(&allowed.0)
            .map_err(|err| GateError::InvalidHost(err.reason().to_owned()))?;
        allowlist.insert(host);
    }
    Ok(allowlist)
}

fn start_server(
    allowlist: BTreeSet<String>,
    log: Arc<GateLog>,
    config: GateConfig,
    net: Arc<dyn Net>,
) -> Result<Running, GateError> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<u16, String>>(1);
    let (stop_tx, stop_rx) = watch::channel(false);
    let thread_allowlist = allowlist.clone();
    let join = thread::Builder::new()
        .name("batonly-network-gate".to_owned())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = ready_tx.send(Err("could not start the gate runtime".to_owned()));
                return;
            };
            runtime.block_on(async move {
                let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).await {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("bind loopback: {err}")));
                        return;
                    }
                };
                let port = match listener.local_addr() {
                    Ok(addr) => addr.port(),
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("local address: {err}")));
                        return;
                    }
                };
                let shared = Arc::new(Shared {
                    allowlist: thread_allowlist,
                    log,
                    net,
                    config,
                });
                shared.log.record(Record {
                    event: GateEventKind::GateStart,
                    host: "",
                    port,
                    decision: Decision::Allow,
                    reason: "started",
                    bytes_up: None,
                    bytes_down: None,
                    duration_ms: None,
                });
                if ready_tx.send(Ok(port)).is_err() {
                    return;
                }
                serve(listener, shared, stop_rx).await;
            });
            runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        })
        .map_err(|err| GateError::Failed(format!("worker thread: {err}")))?;

    match ready_rx.recv() {
        Ok(Ok(port)) => Ok(Running {
            port,
            allowlist,
            stop: stop_tx,
            join: Some(join),
        }),
        Ok(Err(message)) => {
            let _ = join.join();
            Err(GateError::Failed(message))
        }
        Err(_) => {
            let _ = join.join();
            Err(GateError::Failed(
                "gate worker stopped before binding".to_owned(),
            ))
        }
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>, mut stop_rx: watch::Receiver<bool>) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = wait_stop(&mut stop_rx) => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => {
                    while connections.try_join_next().is_some() {}
                    let shared = Arc::clone(&shared);
                    let stop = stop_rx.clone();
                    connections.spawn(async move {
                        handle(stream, shared, stop).await;
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            },
        }
    }
    let grace = shared.config.shutdown_grace;
    let joined = tokio::time::timeout(grace, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if joined.is_err() {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
    let port = listener.local_addr().map_or(0, |addr| addr.port());
    shared.log.record(Record {
        event: GateEventKind::GateStop,
        host: "",
        port,
        decision: Decision::Allow,
        reason: "stopped",
        bytes_up: None,
        bytes_down: None,
        duration_ms: None,
    });
}

async fn wait_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|flag| *flag).await;
}

#[allow(clippy::too_many_lines)] // one connection's full CONNECT-to-tunnel flow in order
async fn handle(mut client: TcpStream, shared: Arc<Shared>, mut stop: watch::Receiver<bool>) {
    let started = Instant::now();
    let read = tokio::select! {
        () = wait_stop(&mut stop) => return,
        result = tokio::time::timeout(
            shared.config.header_timeout,
            read_head(&mut client, shared.config.max_header_bytes),
        ) => result,
    };
    let head = match read {
        Err(_) => {
            deny_request(
                &mut client,
                &shared,
                Refusal::bad_request(408, "client_timeout"),
            )
            .await;
            return;
        }
        Ok(Err(HeadFailure::Io)) => return,
        Ok(Err(failure)) => {
            let reason = match failure {
                HeadFailure::Empty => "empty_request",
                HeadFailure::Incomplete => "incomplete_request",
                HeadFailure::TooLarge => "header_too_large",
                HeadFailure::UnexpectedBody => "unexpected_body",
                HeadFailure::Io => return,
            };
            deny_request(&mut client, &shared, Refusal::bad_request(400, reason)).await;
            return;
        }
        Ok(Ok(head)) => head,
    };

    let target = match parse_request_line(&head) {
        Ok(target) => target,
        Err(refusal) => {
            deny_request(&mut client, &shared, refusal).await;
            return;
        }
    };
    let (host, port) = match allow_target(&shared, &target) {
        Ok(target) => target,
        Err(refusal) => {
            deny_request(&mut client, &shared, refusal).await;
            return;
        }
    };
    shared.log.record(Record {
        event: GateEventKind::Request,
        host: &host,
        port,
        decision: Decision::Allow,
        reason: "allowlisted",
        bytes_up: None,
        bytes_down: None,
        duration_ms: None,
    });

    let upstream = tokio::select! {
        () = wait_stop(&mut stop) => return,
        result = connect_upstream(&shared, &host) => result,
    };
    let upstream = match upstream {
        Ok(upstream) => upstream,
        Err(refusal) => {
            shared.log.record(Record {
                event: GateEventKind::UpstreamRefused,
                host: &host,
                port,
                decision: Decision::Deny,
                reason: refusal.reason,
                bytes_up: None,
                bytes_down: None,
                duration_ms: None,
            });
            let _ = send_error(&mut client, refusal.status, refusal.reason).await;
            return;
        }
    };

    let established = tokio::time::timeout(shared.config.connect_timeout, async {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
    })
    .await;
    if !matches!(established, Ok(Ok(()))) {
        return;
    }
    let hello = tokio::select! {
        () = wait_stop(&mut stop) => {
            record_tunnel_close(&shared, &host, port, 0, 0, started, "stopped");
            return;
        }
        result = tokio::time::timeout(
            shared.config.client_hello_timeout,
            read_client_hello(&mut client, MAX_CLIENT_HELLO_BYTES),
        ) => result,
    };
    let hello = match hello {
        Err(_) => {
            record_post_connect_refusal(&shared, &host, port, "client_hello_timeout");
            return;
        }
        Ok(Err(error)) => {
            record_post_connect_refusal(&shared, &host, port, error.reason());
            return;
        }
        Ok(Ok(hello)) if hello.server_name != host => {
            record_post_connect_refusal(&shared, &host, port, "sni_mismatch");
            return;
        }
        Ok(Ok(hello)) => hello,
    };

    let mut upstream = upstream;
    let forwarded = tokio::time::timeout(
        shared.config.connect_timeout,
        upstream.write_all(&hello.raw),
    )
    .await;
    if !matches!(forwarded, Ok(Ok(()))) {
        record_post_connect_refusal(&shared, &host, port, "client_hello_write_failed");
        return;
    }
    shared.log.record(Record {
        event: GateEventKind::TunnelOpen,
        host: &host,
        port,
        decision: Decision::Allow,
        reason: "connected",
        bytes_up: None,
        bytes_down: None,
        duration_ms: None,
    });

    let hello_bytes = u64::try_from(hello.raw.len()).unwrap_or(u64::MAX);
    let bytes_up = Arc::new(AtomicU64::new(hello_bytes));
    let bytes_down = Arc::new(AtomicU64::new(0));
    let mut client_metered = Metered::new(client, Arc::clone(&bytes_up));
    let mut upstream_metered = Metered::new(upstream, Arc::clone(&bytes_down));
    let outcome = tokio::select! {
        () = wait_stop(&mut stop) => None,
        result = tokio::io::copy_bidirectional(&mut client_metered, &mut upstream_metered) => Some(result),
    };
    let reason = match outcome {
        None => "stopped",
        Some(Ok(_)) => "closed",
        Some(Err(_)) => "io_error",
    };
    shared.log.record(Record {
        event: GateEventKind::TunnelClose,
        host: &host,
        port,
        decision: Decision::Allow,
        reason,
        bytes_up: Some(bytes_up.load(Ordering::Relaxed)),
        bytes_down: Some(bytes_down.load(Ordering::Relaxed)),
        duration_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
    });
}

fn record_post_connect_refusal(shared: &Shared, host: &str, port: u16, reason: &'static str) {
    shared.log.record(Record {
        event: GateEventKind::Request,
        host,
        port,
        decision: Decision::Deny,
        reason,
        bytes_up: None,
        bytes_down: None,
        duration_ms: None,
    });
}

fn record_tunnel_close(
    shared: &Shared,
    host: &str,
    port: u16,
    bytes_up: u64,
    bytes_down: u64,
    started: Instant,
    reason: &'static str,
) {
    shared.log.record(Record {
        event: GateEventKind::TunnelClose,
        host,
        port,
        decision: Decision::Allow,
        reason,
        bytes_up: Some(bytes_up),
        bytes_down: Some(bytes_down),
        duration_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
    });
}

struct Refusal {
    status: u16,
    reason: &'static str,
    host: String,
    port: u16,
}

impl Refusal {
    fn bad_request(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            host: String::new(),
            port: 0,
        }
    }

    fn upstream(reason: &'static str) -> Self {
        Self {
            status: 502,
            reason,
            host: String::new(),
            port: ALLOWED_TUNNEL_PORT,
        }
    }
}

async fn deny_request(client: &mut TcpStream, shared: &Shared, refusal: Refusal) {
    shared.log.record(Record {
        event: GateEventKind::Request,
        host: &refusal.host,
        port: refusal.port,
        decision: Decision::Deny,
        reason: refusal.reason,
        bytes_up: None,
        bytes_down: None,
        duration_ms: None,
    });
    let _ = send_error(client, refusal.status, refusal.reason).await;
}

fn parse_request_line(head: &[u8]) -> Result<String, Refusal> {
    let line = match head.windows(2).position(|window| window == b"\r\n") {
        Some(end) => &head[..end],
        None => head,
    };
    if line.is_empty() {
        return Err(Refusal::bad_request(400, "empty_request_line"));
    }
    if line.iter().any(|byte| !(0x20..=0x7e).contains(byte)) {
        return Err(Refusal::bad_request(400, "malformed_request_line"));
    }
    let text = std::str::from_utf8(line)
        .map_err(|_| Refusal::bad_request(400, "malformed_request_line"))?;
    let mut parts = text.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::bad_request(400, "malformed_request_line"));
    };
    if parts.next().is_some()
        || method.is_empty()
        || target.is_empty()
        || version.is_empty()
        || !version.starts_with("HTTP/")
    {
        return Err(Refusal::bad_request(400, "malformed_request_line"));
    }
    if method != "CONNECT" {
        // Plain HTTP proxy form is deliberately refused; its path, query or
        // headers are never parsed or logged.
        return Err(Refusal::bad_request(405, "only_connect_allowed"));
    }
    Ok(target.to_owned())
}

fn allow_target(shared: &Shared, target: &str) -> Result<(String, u16), Refusal> {
    match parse_connect_target(target) {
        Ok((host, port)) => {
            if shared.allowlist.contains(&host) {
                Ok((host, port))
            } else {
                Err(Refusal {
                    status: 403,
                    reason: "host_not_allowlisted",
                    host,
                    port,
                })
            }
        }
        Err(err) => {
            let (host, port) = parse_safe_authority(Some(target));
            Err(Refusal {
                status: err.status(),
                reason: err.reason(),
                host,
                port,
            })
        }
    }
}

async fn connect_upstream(shared: &Shared, host: &str) -> Result<TcpStream, Refusal> {
    let resolved =
        tokio::time::timeout(shared.config.resolve_timeout, shared.net.resolve(host)).await;
    let addresses = match resolved {
        Ok(Ok(addresses)) if !addresses.is_empty() => addresses,
        Ok(Ok(_)) => return Err(Refusal::upstream("no_resolution")),
        Ok(Err(_)) => return Err(Refusal::upstream("resolution_failed")),
        Err(_) => return Err(Refusal::upstream("resolution_timeout")),
    };
    let mut unique = Vec::new();
    for address in addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    if unique.iter().any(|address| !is_public_ip(*address)) {
        return Err(Refusal::upstream("non_public_resolution"));
    }
    for address in unique.into_iter().take(MAX_ADDRESSES_TO_TRY) {
        let socket = SocketAddr::new(address, ALLOWED_TUNNEL_PORT);
        let connected =
            tokio::time::timeout(shared.config.connect_timeout, shared.net.connect(socket)).await;
        if let Ok(Ok(stream)) = connected {
            return Ok(stream);
        }
    }
    Err(Refusal::upstream("upstream_connect_failed"))
}

enum HeadFailure {
    Empty,
    Incomplete,
    TooLarge,
    UnexpectedBody,
    Io,
}

async fn read_head(stream: &mut TcpStream, max_bytes: usize) -> Result<Vec<u8>, HeadFailure> {
    let mut buffer = Vec::with_capacity(512);
    let mut chunk = [0u8; MAX_UPLOAD_CHUNK];
    loop {
        let read = stream.read(&mut chunk).await.map_err(|_| HeadFailure::Io)?;
        if read == 0 {
            return if buffer.is_empty() {
                Err(HeadFailure::Empty)
            } else {
                Err(HeadFailure::Incomplete)
            };
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > max_bytes {
            return Err(HeadFailure::TooLarge);
        }
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            if end + 4 != buffer.len() {
                return Err(HeadFailure::UnexpectedBody);
            }
            buffer.truncate(end);
            return Ok(buffer);
        }
    }
}

async fn send_error(stream: &mut TcpStream, status: u16, reason: &str) -> io::Result<()> {
    let phrase = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let body = format!("{reason}\n");
    let response = format!(
        "HTTP/1.1 {status} {phrase}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

/// A stream wrapper that counts bytes read from it. Only read bytes are
/// counted; writes pass through unchanged.
struct Metered<T> {
    inner: T,
    read: Arc<AtomicU64>,
}

impl<T> Metered<T> {
    fn new(inner: T, read: Arc<AtomicU64>) -> Self {
        Self { inner, read }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Metered<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        let after = buf.filled().len();
        if after > before {
            let count = u64::try_from(after - before).unwrap_or(u64::MAX);
            this.read.fetch_add(count, Ordering::Relaxed);
        }
        polled
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Metered<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read as _, Write as _};
    use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
    use std::time::Duration;

    use async_trait::async_trait;
    use serde_json::Value;
    use tempfile::tempdir;
    use tokio::net::TcpStream as AsyncTcpStream;

    use crate::log::GateLog;

    #[derive(Default)]
    struct FakeNet {
        resolved: Mutex<HashMap<String, Vec<IpAddr>>>,
        target: Mutex<Option<SocketAddr>>,
        attempted: Mutex<Vec<SocketAddr>>,
    }

    impl FakeNet {
        fn new(entries: &[(&str, &[&str])], target: Option<SocketAddr>) -> Arc<Self> {
            let mut resolved = HashMap::new();
            for (host, addresses) in entries {
                resolved.insert(
                    (*host).to_owned(),
                    addresses
                        .iter()
                        .map(|text| text.parse::<IpAddr>().expect("test address"))
                        .collect(),
                );
            }
            Arc::new(Self {
                resolved: Mutex::new(resolved),
                target: Mutex::new(target),
                attempted: Mutex::new(Vec::new()),
            })
        }

        fn attempted(&self) -> Vec<SocketAddr> {
            lock(&self.attempted).clone()
        }
    }

    #[async_trait]
    impl Net for FakeNet {
        async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
            Ok(lock(&self.resolved).get(host).cloned().unwrap_or_default())
        }

        async fn connect(&self, addr: SocketAddr) -> io::Result<AsyncTcpStream> {
            lock(&self.attempted).push(addr);
            let target = *lock(&self.target);
            match target {
                Some(target) => AsyncTcpStream::connect(target).await,
                None => Err(io::Error::other("no test upstream")),
            }
        }
    }

    fn test_running(
        allowed: &[&str],
        log: Arc<GateLog>,
        net: Arc<dyn Net>,
        config: GateConfig,
    ) -> Running {
        let allowlist = allowed
            .iter()
            .map(|host| normalize_host(host).expect("allowed host"))
            .collect();
        start_server(allowlist, log, config, net).expect("start test gate")
    }

    fn exchange(port: u16, request: &[u8]) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gate");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request).expect("write request");
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    fn read_response_head(stream: &mut TcpStream) -> Vec<u8> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut byte).expect("read response head");
            assert!(read > 0, "connection closed before response head");
            head.push(byte[0]);
        }
        head
    }

    fn wait_for_tunnel_close(log: &GateLog) -> GateEvent {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(event) = log
                .events()
                .into_iter()
                .find(|event| event.event == GateEventKind::TunnelClose)
            {
                return event;
            }
            assert!(Instant::now() < deadline, "tunnel close was not logged");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn connect_request(host: &str) -> Vec<u8> {
        format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n").into_bytes()
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one end-to-end allowed tunnel and its metadata assertions
    fn allowed_connect_tunnels_raw_bytes_and_records_metadata_only() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let echo = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            loop {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        socket.write_all(&buf[..read]).unwrap();
                    }
                }
            }
        });
        let net = FakeNet::new(
            &[("api.anthropic.com", &["93.184.216.34"])],
            Some(upstream_addr),
        );
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("gate.jsonl");
        let log = Arc::new(GateLog::file(log_path.clone()).unwrap());
        let running = test_running(
            &["api.anthropic.com"],
            Arc::clone(&log),
            Arc::clone(&net) as Arc<dyn Net>,
            GateConfig::default(),
        );
        let mut client = TcpStream::connect(("127.0.0.1", running.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let request = b"CONNECT api.anthropic.com:443 HTTP/1.1\r\nHost: api.anthropic.com:443\r\nProxy-Authorization: Basic HEADER-CANARY\r\n\r\n";
        client.write_all(request).unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with(b"HTTP/1.1 200 Connection Established\r\n"));

        let hello = crate::sni::test_client_hello(Some("api.anthropic.com"));
        let payload = b"PAYLOAD-CANARY\x00\xff\x10";
        client.write_all(&hello).unwrap();
        let mut echoed_hello = vec![0u8; hello.len()];
        client.read_exact(&mut echoed_hello).unwrap();
        assert_eq!(echoed_hello, hello);
        client.write_all(payload).unwrap();
        let mut echoed = vec![0u8; payload.len()];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(echoed, payload);

        client.shutdown(Shutdown::Both).unwrap();
        drop(client);
        echo.join().unwrap();
        let close = wait_for_tunnel_close(&log);
        running.stop().unwrap();

        let attempted = net.attempted();
        assert_eq!(
            attempted,
            vec![SocketAddr::new("93.184.216.34".parse().unwrap(), 443)]
        );
        let events = log.events();
        let kinds: Vec<GateEventKind> = events.iter().map(|event| event.event).collect();
        assert!(kinds.contains(&GateEventKind::Request));
        assert!(kinds.contains(&GateEventKind::TunnelOpen));
        assert!(kinds.contains(&GateEventKind::TunnelClose));
        assert_eq!(close.reason, "closed");
        let total = (hello.len() + payload.len()) as u64;
        assert_eq!(close.bytes_up, Some(total));
        assert_eq!(close.bytes_down, Some(total));
        assert_eq!(close.host, "api.anthropic.com");
        assert_eq!(close.port, 443);
        assert!(close.duration_ms.is_some());
        assert!(close.ts.ends_with('Z'));

        let text = std::fs::read_to_string(&log_path).unwrap();
        assert!(!text.contains("PAYLOAD-CANARY"));
        assert!(!text.contains("HEADER-CANARY"));
        assert!(!text.contains("Proxy-Authorization"));
        for line in text.lines() {
            let value: Value = serde_json::from_str(line).unwrap();
            let keys: Vec<&str> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            for key in keys {
                assert!(
                    [
                        "ts",
                        "event",
                        "host",
                        "port",
                        "decision",
                        "reason",
                        "bytes_up",
                        "bytes_down",
                        "duration_ms"
                    ]
                    .contains(&key),
                    "unexpected log key {key}"
                );
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn fragmented_client_hello_with_matching_sni_passes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let echo = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            loop {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => socket.write_all(&buf[..read]).unwrap(),
                }
            }
        });
        let net = FakeNet::new(
            &[("api.anthropic.com", &["93.184.216.34"])],
            Some(upstream_addr),
        );
        let log = Arc::new(GateLog::memory());
        let running = test_running(
            &["api.anthropic.com"],
            Arc::clone(&log),
            net as Arc<dyn Net>,
            GateConfig::default(),
        );
        let mut client = TcpStream::connect(("127.0.0.1", running.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client
            .write_all(&connect_request("api.anthropic.com"))
            .unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with(b"HTTP/1.1 200 Connection Established\r\n"));

        let hello = crate::sni::test_client_hello_split_records(Some("API.Anthropic.COM."), 7);
        for chunk in hello.chunks(3) {
            client.write_all(chunk).unwrap();
        }
        let mut echoed_hello = vec![0u8; hello.len()];
        client.read_exact(&mut echoed_hello).unwrap();
        assert_eq!(echoed_hello, hello);

        let payload = b"AFTER-HELLO-CANARY";
        client.write_all(payload).unwrap();
        let mut echoed = vec![0u8; payload.len()];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(echoed, payload);

        client.shutdown(Shutdown::Both).unwrap();
        drop(client);
        echo.join().unwrap();
        let close = wait_for_tunnel_close(&log);
        running.stop().unwrap();
        assert_eq!(close.reason, "closed");
        let total = (hello.len() + payload.len()) as u64;
        assert_eq!(close.bytes_up, Some(total));
        assert_eq!(close.bytes_down, Some(total));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one matrix of every SNI refusal class
    fn mismatched_missing_invalid_malformed_and_non_tls_hello_are_refused_without_forwarding() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let cases_count = 5usize;
        let received = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received_upstream = Arc::clone(&received);
        let upstream = thread::spawn(move || {
            for _ in 0..cases_count {
                let (mut socket, _) = listener.accept().unwrap();
                socket.write_all(b"UPSTREAM-CANARY").unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0u8; 512];
                loop {
                    match socket.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => bytes.extend_from_slice(&buf[..read]),
                    }
                }
                lock(&received_upstream).push(bytes);
            }
        });
        let net = FakeNet::new(
            &[("api.anthropic.com", &["93.184.216.34"])],
            Some(upstream_addr),
        );
        let log = Arc::new(GateLog::memory());
        let running = test_running(
            &["api.anthropic.com"],
            Arc::clone(&log),
            net as Arc<dyn Net>,
            GateConfig {
                client_hello_timeout: Duration::from_millis(300),
                ..GateConfig::default()
            },
        );
        let valid_hello = crate::sni::test_client_hello(Some("api.anthropic.com"));
        let cases: Vec<(&str, Vec<u8>, &str)> = vec![
            (
                "mismatch",
                crate::sni::test_client_hello(Some("other.example")),
                "sni_mismatch",
            ),
            (
                "missing",
                crate::sni::test_client_hello(None),
                "missing_sni",
            ),
            (
                "invalid",
                crate::sni::test_client_hello(Some("api..anthropic.com")),
                "invalid_sni",
            ),
            (
                "malformed",
                valid_hello[..10].to_vec(),
                "malformed_client_hello",
            ),
            (
                "non-tls",
                b"GET / HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n".to_vec(),
                "non_tls",
            ),
        ];
        for (name, hello, _) in &cases {
            let mut client = TcpStream::connect(("127.0.0.1", running.port)).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            client
                .write_all(&connect_request("api.anthropic.com"))
                .unwrap();
            let head = read_response_head(&mut client);
            assert!(head.starts_with(b"HTTP/1.1 200"), "{name}: {head:?}");
            client.write_all(hello).unwrap();
            let _ = client.shutdown(Shutdown::Write);
            let mut leaked = Vec::new();
            let _ = client.read_to_end(&mut leaked);
            assert!(leaked.is_empty(), "{name}: leaked {leaked:?}");
        }
        running.stop().unwrap();
        upstream.join().unwrap();
        let received = lock(&received);
        assert_eq!(received.len(), cases_count);
        for bytes in received.iter() {
            assert!(bytes.is_empty(), "upstream received {bytes:?}");
        }
        drop(received);

        let refusals = log.refusals();
        for (_, _, reason) in &cases {
            assert!(
                refusals.iter().any(|event| event.reason == *reason),
                "missing refusal {reason}: {refusals:?}"
            );
        }
        assert!(
            !log.events()
                .iter()
                .any(|event| event.event == GateEventKind::TunnelOpen)
        );
        let serialized = serde_json::to_string(&log.events()).unwrap();
        assert!(!serialized.contains("other.example"));
        assert!(!serialized.contains("UPSTREAM-CANARY"));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one matrix of every refusal class
    fn refusals_cover_allowlist_ports_hosts_http_and_protocol() {
        let net = FakeNet::new(
            &[
                ("api.anthropic.com", &["93.184.216.34"]),
                ("private.example", &["10.0.0.1"]),
                ("mixed.example", &["93.184.216.34", "192.168.1.1"]),
                ("empty.example", &[]),
                ("unreachable.example", &["93.184.216.34"]),
            ],
            None,
        );
        let log = Arc::new(GateLog::memory());
        let running = test_running(
            &[
                "api.anthropic.com",
                "private.example",
                "mixed.example",
                "empty.example",
                "unreachable.example",
            ],
            Arc::clone(&log),
            Arc::clone(&net) as Arc<dyn Net>,
            GateConfig::default(),
        );
        let port = running.port;

        let cases: &[(&str, &[u8], &str, &str)] = &[
            (
                "not allowlisted",
                b"CONNECT evil.example:443 HTTP/1.1\r\nHost: evil.example\r\n\r\n",
                "HTTP/1.1 403 Forbidden",
                "host_not_allowlisted",
            ),
            (
                "wrong port",
                b"CONNECT api.anthropic.com:80 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403 Forbidden",
                "port_not_allowed",
            ),
            (
                "plain http",
                b"GET http://api.anthropic.com/CANARYPATH?x=CANARYQUERY HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n",
                "HTTP/1.1 405 Method Not Allowed",
                "only_connect_allowed",
            ),
            (
                "wrong version",
                b"CONNECT api.anthropic.com:443 FTP/1.1\r\n\r\n",
                "HTTP/1.1 400 Bad Request",
                "malformed_request_line",
            ),
            (
                "ipv6 brackets",
                b"CONNECT [::1]:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 400 Bad Request",
                "invalid_target",
            ),
            (
                "ip literal",
                b"CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403 Forbidden",
                "ip_literal_forbidden",
            ),
            (
                "localhost",
                b"CONNECT localhost:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403 Forbidden",
                "local_name_forbidden",
            ),
            (
                "wildcard",
                b"CONNECT *.anthropic.com:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403 Forbidden",
                "wildcard_forbidden",
            ),
            (
                "pipelined body",
                b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\nEARLYDATA",
                "HTTP/1.1 400 Bad Request",
                "unexpected_body",
            ),
            (
                "private dns",
                b"CONNECT private.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 502 Bad Gateway",
                "non_public_resolution",
            ),
            (
                "mixed dns",
                b"CONNECT mixed.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 502 Bad Gateway",
                "non_public_resolution",
            ),
            (
                "empty dns",
                b"CONNECT empty.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 502 Bad Gateway",
                "no_resolution",
            ),
            (
                "upstream unreachable",
                b"CONNECT unreachable.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 502 Bad Gateway",
                "upstream_connect_failed",
            ),
        ];
        for (name, request, status, reason) in cases {
            let response = exchange(port, request);
            assert!(response.starts_with(status), "{name}: {response:?}");
            assert!(response.contains(reason), "{name}: {response:?}");
        }

        // Oversized request head and an incomplete request closing without
        // the blank line are refused as well.
        let oversized = format!(
            "CONNECT api.anthropic.com:443 HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(17_000)
        );
        let response = exchange(port, oversized.as_bytes());
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response:?}"
        );
        assert!(response.contains("header_too_large"), "{response:?}");

        let mut incomplete = TcpStream::connect(("127.0.0.1", port)).unwrap();
        incomplete
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        incomplete.write_all(b"CONNECT api.anthropic.com").unwrap();
        incomplete.shutdown(Shutdown::Write).unwrap();
        let mut out = String::new();
        incomplete.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out:?}");
        assert!(out.contains("incomplete_request"), "{out:?}");

        running.stop().unwrap();
        // Only the allowlisted host with a public resolution reached
        // connect; none of the refused hosts or non-public answers did.
        assert_eq!(
            net.attempted(),
            vec![SocketAddr::new("93.184.216.34".parse().unwrap(), 443)]
        );
        let refused = log.refused_hosts();
        assert!(refused.contains(&"evil.example".to_owned()), "{refused:?}");
        assert!(
            refused.contains(&"private.example".to_owned()),
            "{refused:?}"
        );
        assert!(refused.contains(&"mixed.example".to_owned()), "{refused:?}");
        let serialized = serde_json::to_string(&log.events()).unwrap();
        assert!(!serialized.contains("CANARYPATH"));
        assert!(!serialized.contains("CANARYQUERY"));
        assert!(!serialized.contains("EARLYDATA"));
    }

    #[test]
    fn header_timeout_is_refused_and_logged() {
        let net = FakeNet::new(&[], None);
        let log = Arc::new(GateLog::memory());
        let config = GateConfig {
            header_timeout: Duration::from_millis(100),
            ..GateConfig::default()
        };
        let running = test_running(
            &["api.anthropic.com"],
            Arc::clone(&log),
            net as Arc<dyn Net>,
            config,
        );
        let response = exchange(running.port, b"CONNECT api.anthropic.com");
        assert!(
            response.starts_with("HTTP/1.1 408 Request Timeout"),
            "{response:?}"
        );
        assert!(response.contains("client_timeout"), "{response:?}");
        running.stop().unwrap();
        assert!(
            log.refusals()
                .iter()
                .any(|event| event.reason == "client_timeout")
        );
    }

    #[test]
    fn stop_closes_active_tunnel_and_listener_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let upstream = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            loop {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let net = FakeNet::new(
            &[("api.anthropic.com", &["93.184.216.34"])],
            Some(upstream_addr),
        );
        let log = Arc::new(GateLog::memory());
        let running = test_running(
            &["api.anthropic.com"],
            Arc::clone(&log),
            net as Arc<dyn Net>,
            GateConfig::default(),
        );
        let port = running.port;
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .write_all(&connect_request("api.anthropic.com"))
            .unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with(b"HTTP/1.1 200"));

        let started = Instant::now();
        running.stop().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut byte = [0u8; 1];
        match client.read(&mut byte) {
            Ok(0) | Err(_) => {}
            Ok(_) => panic!("active tunnel still delivered data after stop"),
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(
            TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err(),
            "listener still open after stop"
        );
        upstream.join().unwrap();
        let events = log.events();
        assert!(
            events
                .iter()
                .any(|event| event.event == GateEventKind::GateStart)
        );
        assert!(
            events
                .iter()
                .any(|event| event.event == GateEventKind::GateStop)
        );
        let close = events
            .iter()
            .find(|event| event.event == GateEventKind::TunnelClose)
            .expect("tunnel close on stop");
        assert_eq!(close.reason, "stopped");
    }

    #[test]
    fn local_gate_validates_allowlist_reuses_and_closes() {
        let gate = LocalGate::new();
        assert!(matches!(gate.open(&[]), Err(GateError::InvalidHost(_))));
        assert!(matches!(
            gate.open(&[AllowedHost::new("*.anthropic.com")]),
            Err(GateError::InvalidHost(_))
        ));
        assert!(matches!(
            gate.open(&[AllowedHost::new("127.0.0.1")]),
            Err(GateError::InvalidHost(_))
        ));

        let allowed = [
            AllowedHost::new("api.anthropic.com"),
            AllowedHost::new("console.anthropic.com"),
        ];
        let first = gate.open(&allowed).unwrap();
        assert!(first.0 > 0);
        assert_eq!(gate.port(), Some(first.0));
        let reused = gate.open(&allowed).unwrap();
        assert_eq!(reused, first);
        let different = gate.open(&[AllowedHost::new("api.openai.com")]);
        assert!(matches!(different, Err(GateError::Failed(_))));

        let denial = exchange(first.0, b"CONNECT evil.example:443 HTTP/1.1\r\n\r\n");
        assert!(denial.starts_with("HTTP/1.1 403 Forbidden"), "{denial:?}");
        assert_eq!(gate.refused_hosts(), vec!["evil.example".to_owned()]);
        assert_eq!(gate.refusals().len(), 1);

        gate.close().unwrap();
        assert_eq!(gate.port(), None);
        gate.close().unwrap();
        let reopened = gate.open(&[AllowedHost::new("api.openai.com")]).unwrap();
        assert!(reopened.0 > 0);
        gate.stop().unwrap();

        // Dropping an open gate also releases its listener.
        let temp = LocalGate::new();
        let port = temp.open(&allowed).unwrap().0;
        drop(temp);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
    }
}
