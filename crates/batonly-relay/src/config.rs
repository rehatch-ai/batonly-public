//! Relay configuration: a TOML file, overridden by environment variables and
//! command-line flags (see `main.rs`).
//!
//! Every limit defaults to the free hosted relay's numbers
//! ([relay.md § Limits](../../../docs/protocol/relay.md#limits), O6) and can be
//! changed on a self-hosted relay.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use batonly_relay_client::limits::Limits;

/// The smallest `max_frame` a relay may be configured with: room for the
/// smallest padded envelope plus the framing headroom the relay keeps.
pub const MIN_MAX_FRAME: usize = 16_384;

/// The limits of `pair.open`, one row per `kind` ([relay.md § pair.open and
/// pair.close](../../../docs/protocol/relay.md#pairopen-and-pairclose)), in
/// the relay's units. The numbers themselves have one place, shared with the
/// clients: `batonly_core::pairing` (six-word links) and
/// `batonly_core::pairing::invite` (invite links, invite.md § Values). They
/// are protocol values, the same on every relay, so no file sets them and
/// `hello` does not advertise them.
pub mod pair_tokens {
    use batonly_core::pairing::{self, invite};

    /// `kind` absent or `"pair"`: a six-word token. Longest its
    /// `expires_at` may be ahead of the relay's clock, ms.
    pub const PAIR_MAX_AHEAD_MS: i64 = pairing::LIFETIME_SECS * 1000;
    /// Most uses of a six-word token.
    pub const PAIR_MAX_USES: u32 = pairing::MAX_USES;
    /// `kind: "invite"`. Longest an invite token's `expires_at` may be ahead
    /// of the relay's clock, ms: the link's lifetime plus the clock slack.
    pub const INVITE_MAX_AHEAD_MS: i64 = (invite::LIFETIME_SECS + invite::CLOCK_SLACK_SECS) * 1000;
    /// Most uses of an invite token.
    pub const INVITE_MAX_USES: u32 = invite::TOKEN_USES;
    /// Live invite tokens one device may hold; one more `pair.open` with
    /// `kind: "invite"` gets `relay.quota_exceeded`.
    pub const INVITES_PER_DEVICE: u32 = invite::TOKENS_PER_DEVICE;
    /// The `kind` of an invite token.
    pub const INVITE_KIND: &str = invite::PAIR_OPEN_KIND;
    /// The `kind` a six-word token may name explicitly.
    pub const PAIR_KIND: &str = "pair";

    /// `ms` in words for an error message: "15 minutes", "24 hours and 5
    /// minutes".
    #[must_use]
    pub fn ahead_text(ms: i64) -> String {
        let minutes = ms / 60_000;
        let (h, m) = (minutes / 60, minutes % 60);
        let unit =
            |n: i64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        match (h, m) {
            (0, m) => unit(m, "minute", "minutes"),
            (h, 0) => unit(h, "hour", "hours"),
            (h, m) => format!(
                "{} and {}",
                unit(h, "hour", "hours"),
                unit(m, "minute", "minutes")
            ),
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn ahead_text_says_the_limits_in_words() {
            assert_eq!(super::ahead_text(super::PAIR_MAX_AHEAD_MS), "15 minutes");
            assert_eq!(
                super::ahead_text(super::INVITE_MAX_AHEAD_MS),
                "24 hours and 5 minutes"
            );
            assert_eq!(super::ahead_text(3_600_000), "1 hour");
        }
    }
}

/// Longest `stream_idle_s`, `stream_rendezvous_s` and `stream_hold_s`.
const MAX_STREAM_WAIT_S: u64 = 3600;

/// `[limits]` keys a file may set that `hello` does not advertise.
const SERVER_ONLY_LIMITS: &[&str] = &[
    "max_connections",
    "max_tls_handshakes",
    "preauth_per_ip",
    "upgrades_per_ip_per_min",
];

/// Timers. Not advertised; the defaults are relay.md's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Timeouts {
    /// Time a client has to send `auth` after `hello`, ms (relay.md: 10 s).
    pub auth_ms: u64,
    /// Time a client has to send the HTTP request headers (before the
    /// WebSocket upgrade), ms.
    pub header_ms: u64,
    /// A connection with no traffic for this long is closed, ms (90 s).
    pub idle_ms: u64,
    /// How often expired envelopes, pairing tokens, de-dup entries and old
    /// connection logs are swept, ms.
    pub sweep_ms: u64,
    /// How long shutdown waits for connections to close, ms.
    pub shutdown_grace_ms: u64,
    /// Longest one blob sweep runs before it stops for this round, ms.
    pub blob_sweep_budget_ms: u64,
    /// How often the relay logs its counters (connections, envelopes,
    /// errors) at `info`, ms; 0 turns the line off (#38).
    pub stats_ms: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            auth_ms: 10_000,
            header_ms: 10_000,
            idle_ms: 90_000,
            sweep_ms: 5_000,
            shutdown_grace_ms: 5_000,
            blob_sweep_budget_ms: 20_000,
            stats_ms: 300_000,
        }
    }
}

impl Timeouts {
    /// `auth_ms` as a duration.
    #[must_use]
    pub fn auth(&self) -> Duration {
        Duration::from_millis(self.auth_ms)
    }
    /// `header_ms` as a duration.
    #[must_use]
    pub fn header(&self) -> Duration {
        Duration::from_millis(self.header_ms)
    }
    /// `idle_ms` as a duration.
    #[must_use]
    pub fn idle(&self) -> Duration {
        Duration::from_millis(self.idle_ms)
    }
    /// `sweep_ms` as a duration.
    #[must_use]
    pub fn sweep(&self) -> Duration {
        Duration::from_millis(self.sweep_ms)
    }
    /// `blob_sweep_budget_ms` as a duration.
    #[must_use]
    pub fn blob_sweep_budget(&self) -> Duration {
        Duration::from_millis(self.blob_sweep_budget_ms)
    }
    /// `stats_ms` as a duration; `None` when off.
    #[must_use]
    pub fn stats(&self) -> Option<Duration> {
        (self.stats_ms > 0).then(|| Duration::from_millis(self.stats_ms))
    }
    /// `shutdown_grace_ms` as a duration.
    #[must_use]
    pub fn shutdown_grace(&self) -> Duration {
        Duration::from_millis(self.shutdown_grace_ms)
    }
}

/// TLS certificate and key, PEM files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// Certificate chain, PEM.
    pub cert: PathBuf,
    /// Private key, PEM (PKCS#8, PKCS#1 or SEC1).
    pub key: PathBuf,
}

/// The whole relay configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address to listen on.
    pub listen: SocketAddr,
    /// SQLite database file. `None` keeps the mailbox in memory (tests and
    /// trying the relay out; nothing survives a restart).
    pub db: Option<PathBuf>,
    /// The host name clients dial; devices sign it in `auth`
    /// ([relay.md § Device auth](../../../docs/protocol/relay.md#device-auth)).
    pub relay_id: String,
    /// Serve `wss://` with this certificate.
    pub tls: Option<TlsConfig>,
    /// Plain `ws://` behind a reverse proxy on the same host that
    /// terminates TLS. The client IP is then taken from the last
    /// `X-Forwarded-For` entry, so `listen` must be a loopback address
    /// (#145 L1): anyone who could reach the port directly could pick their
    /// own IP for the per-IP limits.
    pub behind_proxy: bool,
    /// Days to keep connection logs (device ID, IP, times). At most 7
    /// ([relay.md § What the relay can and cannot see](../../../docs/protocol/relay.md#what-the-relay-can-and-cannot-see)).
    pub conn_log_days: u32,
    /// Limits, advertised in `hello`.
    pub limits: Limits,
    /// Timers.
    pub timeouts: Timeouts,
    /// Blob store (#12). Off unless `blobs.backend` is set.
    pub blobs: BlobConfig,
    /// A trusted proxy in front of the relay, for the client's IP (#38).
    pub proxy: ProxyConfig,
    /// The Prometheus metrics endpoint (#38). Off unless `metrics.listen`
    /// is set.
    pub metrics: MetricsConfig,
    /// The Mode 3 stream endpoint, `/v1/stream` (#22). On by default.
    pub stream: StreamConfig,
    /// Opt-in beta usage vitals, `POST /v1/vitals` (G22a). Off by default.
    pub vitals: VitalsConfig,
    /// Web pages that may connect, and the rules for their connections
    /// (N12, #1410). No page may connect by default.
    pub browser: BrowserConfig,
}

/// `[browser]`: which web pages may open a WebSocket to the relay, and the
/// rules for those connections (N12 of the Phase 2D note, #1410). Every
/// browser setting lives here, in one place.
///
/// A connection is a *browser connection* when its upgrade carries an
/// `Origin` header. An upgrade whose `Origin` is not in `origins` is refused
/// with HTTP 403 before anything else happens; one with no `Origin` (the
/// apps and the connector) is served as before, with none of these rules.
/// `Origin` proves nothing about a program that is not a browser: it stops
/// other web pages from using their visitors' browsers to reach the relay,
/// and it picks the rules below.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserConfig {
    /// Exact origins (`https://host` or `https://host:port`, lowercase, no
    /// path) whose pages may connect. Empty by default, so a self-hosted
    /// relay refuses every browser until its operator lists a page.
    /// `http://` only for a loopback host (a page served locally in tests).
    /// The hosted relay lists `https://pair.batonly.ai` (N7, N12).
    pub origins: Vec<String>,
    /// New devices per IPv4 address per hour whose first `auth` comes over
    /// a browser connection. Higher than the apps' `new_devices_per_ip_per_hour`
    /// because many phones share one IPv4 address behind a carrier's
    /// address translation. Counted apart from the apps' limit.
    pub new_devices_per_ipv4_per_hour: u32,
    /// The same per IPv6 /64.
    pub new_devices_per_ipv6_per_hour: u32,
    /// How often the relay pings a browser connection after `auth`, ms. A
    /// page's script cannot send WebSocket pings, but its browser answers
    /// the relay's by itself, and that answer counts as traffic for
    /// `timeouts.idle_ms` without using any of the device's request limits.
    pub ping_ms: u64,
    /// Largest file a page may upload (`blob.put` on a browser connection),
    /// in bytes of the file before it is sealed: the Phase 3 friend-file cap
    /// `batonly_core::file::FRIEND_FILE_MAX_BYTES` (64 MiB of any type). The
    /// relay checks the sealed size, [`BrowserConfig::file_max_sealed`].
    /// Downloads are not bounded by it: a piece the owner's computer sends
    /// back is held to `limits.blob_max_size` like any blob.
    pub file_max_bytes: u64,
    /// Longest the relay keeps a file a page uploaded, seconds: N22's 7
    /// days. A page's `expires_at` is clamped to it, and to
    /// `limits.blob_max_ttl` when that is shorter.
    pub file_max_ttl_secs: u64,
}

/// The default page-upload cap: the Phase 3 friend-file cap
/// `batonly_core::file::FRIEND_FILE_MAX_BYTES` (64 MiB of any type), one
/// sealed file fitting inside the default 128 MiB `limits.blob_max_size`.
pub const BROWSER_FILE_MAX_BYTES: u64 = batonly_core::file::FRIEND_FILE_MAX_BYTES;
/// N22's longest hold for a friend's file at the relay: 7 days.
pub const BROWSER_FILE_MAX_TTL_SECS: u64 = 7 * 24 * 3600;
/// The default relay-wide blob storage cap: the Phase 3 aggregate
/// friend-file storage limit
/// `batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES` (10 GiB). It counts
/// every stored blob record, including browser uploads.
pub const BLOB_MAX_TOTAL_BYTES: u64 = batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES;

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            origins: Vec::new(),
            new_devices_per_ipv4_per_hour: 30,
            new_devices_per_ipv6_per_hour: 10,
            ping_ms: 30_000,
            file_max_bytes: BROWSER_FILE_MAX_BYTES,
            file_max_ttl_secs: BROWSER_FILE_MAX_TTL_SECS,
        }
    }
}

impl BrowserConfig {
    /// `ping_ms` as a duration.
    #[must_use]
    pub fn ping(&self) -> Duration {
        Duration::from_millis(self.ping_ms)
    }

    /// Whether `origin`, an `Origin` header's exact value, is listed.
    #[must_use]
    pub fn allows(&self, origin: &str) -> bool {
        self.origins.iter().any(|o| o == origin)
    }

    /// The largest sealed object a page may upload: `file_max_bytes` of
    /// any content sealed as a blob ([`batonly_core::blob::ciphertext_len`]).
    #[must_use]
    pub fn file_max_sealed(&self) -> u64 {
        batonly_core::blob::ciphertext_len(self.file_max_bytes).unwrap_or(u64::MAX)
    }

    /// How long a page's upload may live, seconds: `file_max_ttl_secs`, or
    /// `blob_max_ttl` when that is shorter.
    #[must_use]
    pub fn file_ttl_secs(&self, blob_max_ttl: u64) -> u64 {
        self.file_max_ttl_secs.min(blob_max_ttl)
    }

    fn validate(&self, idle_ms: u64, limits: &Limits) -> Result<(), ConfigError> {
        let bad = |m: &str| Err(ConfigError::Invalid(m.to_owned()));
        if let Some(o) = self.origins.iter().find(|o| !origin_ok(o)) {
            return Err(ConfigError::Invalid(format!(
                "browser.origins: {o:?} is not an origin: use https://host or https://host:port, \
                 lowercase, with no path or trailing slash (http:// only for a loopback host)"
            )));
        }
        if self.new_devices_per_ipv4_per_hour == 0 || self.new_devices_per_ipv6_per_hour == 0 {
            return bad(
                "browser.new_devices_per_ipv4_per_hour and new_devices_per_ipv6_per_hour must be \
                 positive",
            );
        }
        // Checked only once a page may connect: with no origin listed there
        // is no browser connection to ping, and an apps-only relay's
        // `timeouts.idle_ms` stays free.
        if !self.origins.is_empty() && (self.ping_ms < 1000 || self.ping_ms >= idle_ms) {
            return bad("browser.ping_ms must be at least 1000 and below timeouts.idle_ms");
        }
        // Checked only once a page may connect, as the ping is.
        if self.origins.is_empty() {
            return Ok(());
        }
        if self.file_max_bytes == 0 || self.file_max_sealed() > limits.blob_max_size {
            return bad(
                "browser.file_max_bytes must be positive and, sealed, at most limits.blob_max_size",
            );
        }
        if !(60..=BROWSER_FILE_MAX_TTL_SECS).contains(&self.file_max_ttl_secs) {
            return bad("browser.file_max_ttl_secs must be 60 to 604800 (7 days)");
        }
        Ok(())
    }
}

/// Whether `o` is written the way a browser sends it in `Origin`
/// (RFC 6454 § 6.1): `scheme://host[:port]`, lowercase, nothing after the
/// authority. `https` only, or `http` to a loopback host.
fn origin_ok(o: &str) -> bool {
    let Some((scheme, rest)) = o.split_once("://") else {
        return false;
    };
    if o != o.to_ascii_lowercase() || rest.contains(['/', '@', '?', '#']) {
        return false;
    }
    let Ok(auth) = rest.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = auth.host().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return false;
    }
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    // A browser leaves the scheme's default port out of `Origin`.
    let default_port = match scheme {
        "https" => 443,
        "http" if loopback => 80,
        _ => return false,
    };
    auth.port_u16() != Some(default_port) && !rest.ends_with(':')
}

/// `[vitals]`: the usage-vitals collector (G22a, #1227). Off until a relay
/// is set up for it on purpose. See `crate::vitals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VitalsConfig {
    /// Serve `POST /v1/vitals`. Off: the route answers 404 like any other
    /// unknown path.
    pub enabled: bool,
    /// The vitals database file. `None`: the relay's `db` path with
    /// `.vitals` added (in memory when the relay has no database file).
    pub db: Option<PathBuf>,
    /// Days to keep raw rows. At most 90.
    pub retention_days: u32,
    /// Events one install may send per hour.
    pub per_install_per_hour: u64,
    /// Events the whole route accepts per minute.
    pub global_per_minute: u64,
    /// Most raw rows kept at once; the oldest go first. A day of `ts` may
    /// hold `max_rows / retention_days` of them, so one day's flood costs one
    /// day.
    pub max_rows: u64,
    /// First sights of an install ID the route takes per minute: made-up IDs
    /// are drawn from this small bucket, not from the route's own.
    pub new_installs_per_minute: u64,
    /// Seconds a request body may take to arrive (1 to 30).
    pub body_wait_s: u64,
}

impl Default for VitalsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            db: None,
            retention_days: 90,
            per_install_per_hour: 60,
            global_per_minute: 600,
            max_rows: 1_000_000,
            new_installs_per_minute: 120,
            body_wait_s: 5,
        }
    }
}

impl VitalsConfig {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.retention_days == 0
            || self.retention_days > 90
            || self.per_install_per_hour == 0
            || self.global_per_minute == 0
            || self.max_rows == 0
            || self.new_installs_per_minute == 0
            || self.per_install_per_hour > 10_000
            || self.global_per_minute > 100_000
            || self.new_installs_per_minute > 100_000
            || self.max_rows > 50_000_000
            || !(1..=30).contains(&self.body_wait_s)
        {
            return Err(ConfigError::Invalid(
                "vitals.retention_days must be 1 to 90, body_wait_s 1 to 30, and \
                 per_install_per_hour (at most 10000), global_per_minute and \
                 new_installs_per_minute (at most 100000) and max_rows (at most 50000000) positive"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// The database file this relay uses: `db`, else `relay_db` with
    /// `.vitals` added, else none (in memory).
    #[must_use]
    pub fn path(&self, relay_db: Option<&Path>) -> Option<PathBuf> {
        self.db.clone().or_else(|| {
            relay_db.map(|p| {
                let mut s = p.as_os_str().to_owned();
                s.push(".vitals");
                PathBuf::from(s)
            })
        })
    }
}

/// `[stream]`: the Mode 3 stream endpoint, `/v1/stream`
/// ([mode3.md § 3](../../../docs/protocol/mode3.md#3-the-stream-relay-feature)).
/// Its limits are the `stream_*` keys under `[limits]`, since clients see
/// them in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamConfig {
    /// Serve `/v1/stream` and advertise the `"stream"` feature in `hello`.
    pub enabled: bool,
    /// The `stream_url` advertised in `hello`, when the stream endpoint is
    /// served on another host of the same domain (for example
    /// `wss://stream.relay.example/v1/stream`, a host that bypasses a CDN).
    /// `None`: the URL the client dialled, with the path `/v1/stream`.
    pub url: Option<String>,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            url: None,
        }
    }
}

impl StreamConfig {
    fn validate(&self, l: &Limits, relay_id: &str) -> Result<(), ConfigError> {
        let bad = |m: &str| Err(ConfigError::Invalid(m.to_owned()));
        if l.stream_max_open == 0
            || l.stream_opens_per_peer_per_hour == 0
            || l.stream_idle_s == 0
            || l.stream_rendezvous_s == 0
            || l.stream_hold_s == 0
        {
            return bad(
                "limits.stream_max_open, stream_opens_per_peer_per_hour, stream_idle_s, \
                 stream_rendezvous_s and stream_hold_s must be positive",
            );
        }
        if l.stream_idle_s > MAX_STREAM_WAIT_S
            || l.stream_rendezvous_s > MAX_STREAM_WAIT_S
            || l.stream_hold_s > MAX_STREAM_WAIT_S
        {
            return bad(
                "limits.stream_idle_s, stream_rendezvous_s and stream_hold_s must be at most 3600",
            );
        }
        if l.stream_hold_s > l.stream_idle_s {
            return bad("limits.stream_hold_s must be at most limits.stream_idle_s");
        }
        if !(1024..=1_048_576).contains(&l.stream_frame_max) {
            return bad("limits.stream_frame_max must be 1024 to 1048576");
        }
        let frame = l.stream_frame_max as u64;
        if l.stream_rate < frame
            || l.stream_bytes_per_hour < frame
            || l.stream_pair_bytes_per_hour < frame
        {
            return bad(
                "limits.stream_rate, stream_bytes_per_hour and stream_pair_bytes_per_hour must \
                 each be at least limits.stream_frame_max",
            );
        }
        if let Some(u) = &self.url
            && !stream_url_ok(u, relay_id)
        {
            return bad(
                "stream.url must be wss://<host>/v1/stream (ws:// only on loopback), on relay_id's \
                 host or another host of the same domain",
            );
        }
        Ok(())
    }
}

/// Whether `url` may be advertised as `stream_url`: `wss://` (`ws://` only
/// to a loopback host), path `/v1/stream`, no query or user info, and a
/// host that is `relay_id` or shares its last two labels. That is an
/// approximation of "the same registrable domain" (mode3.md § 3.1); clients
/// apply the real rule.
fn stream_url_ok(url: &str, relay_id: &str) -> bool {
    // The clients' own rule (mode3.md § 3.1), so a relay can't be configured
    // to advertise a stream_url its clients would refuse.
    // A relay on a loopback host serves plain ws:// in tests and trials.
    let bare = relay_id.trim_start_matches('[').trim_end_matches(']');
    let loopback = bare == "localhost"
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let scheme = if loopback { "ws" } else { "wss" };
    batonly_relay_client::stream::url::check_stream_url(
        url,
        &format!("{scheme}://{relay_id}/v1/ws"),
    )
    .is_ok()
}

/// `[metrics]`: a Prometheus text endpoint, `GET /metrics`, on its own
/// listener. It is never served on the public listener, and `listen` must
/// be a loopback address: the metrics are aggregates with no device IDs or
/// addresses, but they describe the relay's load and are for its operator
/// only (`crate::metrics`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsConfig {
    /// Loopback address to serve `/metrics` on, for example
    /// `127.0.0.1:9464`. `None`: no metrics endpoint.
    pub listen: Option<SocketAddr>,
}

impl MetricsConfig {
    fn validate(&self, public: SocketAddr) -> Result<(), ConfigError> {
        let Some(m) = self.listen else {
            return Ok(());
        };
        let bad = |s: &str| Err(ConfigError::Invalid(s.to_owned()));
        if !m.ip().is_loopback() {
            return bad(
                "metrics.listen must be a loopback address (127.0.0.1 or ::1): \
                 the metrics endpoint is for the operator, never public",
            );
        }
        if m.port() != 0 && m.port() == public.port() {
            return bad("metrics.listen must use a different port from listen");
        }
        Ok(())
    }
}

/// A proxy whose client-address header the relay believes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrustedProxy {
    /// None: the client is the TCP peer (or, with `behind_proxy`, the last
    /// `X-Forwarded-For` entry).
    #[default]
    None,
    /// Cloudflare: `CF-Connecting-IP`, believed only from a TCP peer inside
    /// Cloudflare's ranges ([`crate::proxy`]).
    Cloudflare,
}

/// `[proxy]`: where the client's IP address comes from when the relay is
/// behind a proxy such as Cloudflare. Per-IP limits and the connection log
/// use that address.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyConfig {
    /// Which proxy to trust.
    pub trusted: TrustedProxy,
    /// A file of IP ranges (one CIDR per line, `#` comments) that replaces
    /// the list embedded for `trusted`, for when the proxy's ranges change
    /// before the relay is rebuilt.
    pub ranges_file: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8443)),
            db: None,
            relay_id: "localhost".to_owned(),
            tls: None,
            behind_proxy: false,
            conn_log_days: 7,
            limits: Limits::default(),
            timeouts: Timeouts::default(),
            blobs: BlobConfig::default(),
            proxy: ProxyConfig::default(),
            metrics: MetricsConfig::default(),
            stream: StreamConfig::default(),
            vitals: VitalsConfig::default(),
            browser: BrowserConfig::default(),
        }
    }
}

/// Where blob ciphertext is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlobBackend {
    /// No blob store: blob operations answer `relay.bad_request`.
    #[default]
    Off,
    /// In the relay process's memory, served by the relay itself under
    /// `/v1/blobs/` with HMAC-signed URLs. For tests and trying the relay
    /// out: nothing survives a restart.
    Memory,
    /// An S3-compatible bucket (Cloudflare R2, `MinIO`, AWS S3), reached by
    /// clients through `SigV4` pre-signed URLs.
    S3,
}

/// A secret configuration value. `Debug` and `Serialize` never show it.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret.
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// The secret itself.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether it is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("<redacted>")
    }
}

/// An S3-compatible bucket. It MUST have a lifecycle rule expiring every
/// object after `limits.blob_max_ttl` plus a day (relay.md § Blobs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct S3Config {
    /// Endpoint URL, `https://` (`http://` only on loopback), no path:
    /// `https://<account>.r2.cloudflarestorage.com`, `http://127.0.0.1:9000`.
    pub endpoint: String,
    /// Bucket name.
    pub bucket: String,
    /// Region (`auto` for R2, `us-east-1` for `MinIO`).
    pub region: String,
    /// Path-style URLs (`endpoint/bucket/key`), which R2 and `MinIO`
    /// accept; `false` for virtual-hosted style (`bucket.endpoint/key`).
    pub path_style: bool,
    /// Access key ID. Prefer `BATONLY_RELAY_S3_ACCESS_KEY_ID`.
    pub access_key_id: String,
    /// Secret access key. Prefer `BATONLY_RELAY_S3_SECRET_ACCESS_KEY`;
    /// never written back out.
    pub secret_access_key: Secret,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            bucket: String::new(),
            region: "auto".to_owned(),
            path_style: true,
            access_key_id: String::new(),
            secret_access_key: Secret::default(),
        }
    }
}

/// The blob store (#12): where ciphertext lives, where the relay keeps its
/// blob records, and how long pre-signed URLs last. Size, quota and
/// lifetime limits are in [`Limits`] (`blob_*`), since clients see them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlobConfig {
    /// Storage backend.
    pub backend: BlobBackend,
    /// SQLite file for blob records (uploader, readers, size, expiry).
    /// `None` keeps them in memory. Required when the mailbox `db` is set,
    /// so records survive a restart as the envelopes that point at them do.
    pub db: Option<PathBuf>,
    /// Lifetime of a pre-signed upload URL, seconds.
    pub put_url_ttl_secs: u64,
    /// Lifetime of a pre-signed download URL, seconds.
    pub get_url_ttl_secs: u64,
    /// How long an upload may keep arriving after its URL has expired,
    /// seconds: S3 checks expiry when a request starts, not when its body
    /// ends. A doomed blob's object is deleted only this long after its
    /// upload URL died, and deleted again this long after that. At least
    /// the longest upload a client may make (`BlobHttp`'s 15-minute
    /// transfer limit, plus slack).
    pub upload_grace_secs: u64,
    /// Memory backend: the slowest transfer rate the relay waits for,
    /// bytes per second. A signed upload or download gets 60 s plus its
    /// size at this rate, and never more than `upload_grace_secs`; past
    /// that the relay closes the connection (#200).
    pub transfer_min_rate: u64,
    /// Memory backend: signed uploads and downloads one device may have in
    /// flight at once, counted by the device the URL was issued to; one
    /// more gets `429` (#200).
    pub max_transfers_per_device: u32,
    /// Most `readers` on one blob.
    pub max_readers: u32,
    /// Memory backend: the base URL clients reach this relay's `/v1/blobs/`
    /// at. Required unless the relay listens on loopback, where it defaults
    /// to the listen address (`http://` or `https://`).
    pub public_url: Option<String>,
    /// Memory backend: total bytes held.
    pub memory_max_bytes: u64,
    /// Blob bytes (ciphertext) the whole relay may hold at once, counted
    /// like the per-device quota (every blob storage may still hold); a
    /// `blob.put` over it gets `relay.quota_exceeded` (#145, BL-4). Defaults
    /// to `BLOB_MAX_TOTAL_BYTES` (10 GiB, the Phase 3 aggregate friend-file
    /// storage limit). With the blob backend on this must be a finite cap
    /// of at least `limits.blob_max_size`; the relay refuses to start
    /// otherwise.
    pub max_total_bytes: Option<u64>,
    /// S3 backend settings.
    pub s3: S3Config,
}

impl Default for BlobConfig {
    fn default() -> Self {
        Self {
            backend: BlobBackend::Off,
            db: None,
            put_url_ttl_secs: 900,
            get_url_ttl_secs: 300,
            upload_grace_secs: 960,
            transfer_min_rate: 8 * 1024,
            max_transfers_per_device: 8,
            max_readers: 8,
            public_url: None,
            memory_max_bytes: 256 * 1024 * 1024,
            max_total_bytes: Some(BLOB_MAX_TOTAL_BYTES),
            s3: S3Config::default(),
        }
    }
}

/// Smallest `blobs.upload_grace_secs`: shorter cuts off uploads that began
/// before their URL expired (#319).
pub const MIN_UPLOAD_GRACE_SECS: u64 = 30;

/// Whether `host` (a host name or IP literal, no port) is a loopback one.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Whether `url` is `https://host[:port]`, or `http://` to a loopback host,
/// with no path beyond `/`, no query and no user info.
#[must_use]
pub fn endpoint_ok(url: &str) -> bool {
    let Ok(uri) = url.parse::<http::Uri>() else {
        return false;
    };
    let host = uri.host().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let path_ok = uri.path() == "/" || uri.path().is_empty();
    let no_userinfo = uri.authority().is_some_and(|a| !a.as_str().contains('@'));
    !host.is_empty()
        && path_ok
        && uri.query().is_none()
        && no_userinfo
        && match uri.scheme_str() {
            Some("https") => true,
            Some("http") => loopback,
            _ => false,
        }
}

impl BlobConfig {
    /// How long the memory backend waits for a signed transfer of `size`
    /// bytes, from its headers to its last byte: 60 s plus `size` at
    /// `transfer_min_rate`, at most `upload_grace_secs` (#145 L7, #200).
    #[must_use]
    pub fn transfer_deadline(&self, size: u64) -> Duration {
        let secs = 60u64.saturating_add(size.div_ceil(self.transfer_min_rate.max(1)));
        Duration::from_secs(secs.min(self.upload_grace_secs))
    }

    #[allow(clippy::too_many_lines)] // one flat list of rules
    fn validate(
        &self,
        l: &Limits,
        mailbox_db: bool,
        relay_id: &str,
        listen: SocketAddr,
    ) -> Result<(), ConfigError> {
        let bad = |m: &str| Err(ConfigError::Invalid(m.to_owned()));
        if self.backend == BlobBackend::Off {
            return Ok(());
        }
        if mailbox_db && self.db.is_none() {
            return bad("blobs.db is required when db is set, so blob records survive a restart");
        }
        if !(1..=3600).contains(&self.put_url_ttl_secs)
            || !(1..=3600).contains(&self.get_url_ttl_secs)
        {
            return bad("blobs.put_url_ttl_secs and blobs.get_url_ttl_secs must be 1 to 3600");
        }
        // The floor is for relays others dial; a loopback relay (local
        // development and tests) may set a short grace to test cut-offs.
        let min_grace = if is_loopback_host(relay_id) {
            1
        } else {
            MIN_UPLOAD_GRACE_SECS
        };
        if !(min_grace..=86_400).contains(&self.upload_grace_secs) {
            return bad(
                "blobs.upload_grace_secs must be 30 to 86400 (1 to 86400 when relay_id is a loopback host)",
            );
        }
        if self.transfer_min_rate == 0 {
            return bad("blobs.transfer_min_rate must be positive");
        }
        if !(1..=256).contains(&self.max_transfers_per_device) {
            return bad("blobs.max_transfers_per_device must be 1 to 256");
        }
        if !(1..=64).contains(&self.max_readers) {
            return bad("blobs.max_readers must be 1 to 64");
        }
        if l.blob_max_size == 0
            || l.blob_max_size > l.blob_bytes
            || l.blob_items == 0
            || l.blob_ops_per_min == 0
        {
            return bad(
                "limits.blob_max_size must be positive and at most limits.blob_bytes; \
                 blob_items and blob_ops_per_min must be positive",
            );
        }
        if l.blob_max_ttl < 60 || l.blob_max_ttl > l.max_ttl {
            return bad("limits.blob_max_ttl must be 60 seconds to limits.max_ttl");
        }
        let Some(max_total) = self.max_total_bytes else {
            return bad(
                "blobs.max_total_bytes must be set to a finite total storage cap in bytes \
                 (it defaults to 10 GiB)",
            );
        };
        if max_total < l.blob_max_size {
            return bad("blobs.max_total_bytes must be at least limits.blob_max_size");
        }
        match self.backend {
            BlobBackend::Off => {}
            BlobBackend::Memory => {
                // #492: without a public URL the relay hands out its own
                // listen address, which clients refuse behind a proxy.
                if self.public_url.is_none()
                    && (!is_loopback_host(relay_id) || !listen.ip().is_loopback())
                {
                    return bad(
                        "blobs.public_url is required for the memory backend unless relay_id \
                         is a loopback host and the relay listens on loopback (clients refuse \
                         loopback download URLs)",
                    );
                }
                if let Some(u) = &self.public_url {
                    if !endpoint_ok(u) {
                        return bad("blobs.public_url must be https:// (http:// only on loopback)");
                    }
                    let host = u
                        .parse::<http::Uri>()
                        .ok()
                        .and_then(|u| u.host().map(str::to_owned))
                        .unwrap_or_default();
                    if is_loopback_host(&host) && !is_loopback_host(relay_id) {
                        return bad(
                            "blobs.public_url is a loopback address but relay_id is not: \
                             clients would be given download URLs they refuse",
                        );
                    }
                }
                if self.memory_max_bytes < l.blob_max_size {
                    return bad("blobs.memory_max_bytes must be at least limits.blob_max_size");
                }
            }
            BlobBackend::S3 => {
                let s3 = &self.s3;
                if !endpoint_ok(&s3.endpoint) {
                    return bad(
                        "blobs.s3.endpoint must be https://host[:port] (http:// only on loopback)",
                    );
                }
                let bucket_ok = (3..=63).contains(&s3.bucket.len())
                    && s3.bucket.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.'
                    });
                if !bucket_ok {
                    return bad("blobs.s3.bucket must be a valid bucket name");
                }
                if s3.region.is_empty()
                    || !s3
                        .region
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return bad("blobs.s3.region must be set (\"auto\" for R2)");
                }
                if s3.access_key_id.is_empty() || s3.secret_access_key.is_empty() {
                    return bad(
                        "blobs.s3 needs credentials: set BATONLY_RELAY_S3_ACCESS_KEY_ID and \
                         BATONLY_RELAY_S3_SECRET_ACCESS_KEY",
                    );
                }
            }
        }
        Ok(())
    }
}

/// A configuration that cannot be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not valid TOML for this configuration.
    #[error("invalid config file {path}: {source}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// Why.
        source: toml::de::Error,
    },
    /// A rule below was broken.
    #[error("{0}")]
    Invalid(String),
}

impl Config {
    /// Read a TOML file.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Read`] or [`ConfigError::Parse`].
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text).map_err(|e| match e {
            ConfigError::Parse { source, .. } => ConfigError::Parse {
                path: path.to_owned(),
                source,
            },
            other => other,
        })
    }

    /// Parse TOML text. Unknown keys are errors, so typos do not pass silently.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Parse`] or [`ConfigError::Invalid`].
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let parse_err = |source| ConfigError::Parse {
            path: PathBuf::new(),
            source,
        };
        let config: Self = toml::from_str(text).map_err(parse_err)?;
        let raw: toml::Table = toml::from_str(text).map_err(parse_err)?;
        if let Some(toml::Value::Table(limits)) = raw.get("limits") {
            let known = serde_json::to_value(Limits::default()).unwrap_or_default();
            if let Some(k) = limits.keys().find(|k| {
                known.get(k.as_str()).is_none() && !SERVER_ONLY_LIMITS.contains(&k.as_str())
            }) {
                return Err(ConfigError::Invalid(format!("unknown key limits.{k}")));
            }
        }
        Ok(config)
    }

    /// The most live de-dup entries a sender holds for envelopes to one
    /// recipient (pairing-NEW-3): its share of that recipient's mailbox
    /// (envelopes that wait) plus an hour of its pushes (envelopes acked,
    /// purged or expired within the last hour), so
    /// `mailbox_items_per_sender + push_burst + 60 × push_per_min`.
    #[must_use]
    pub fn dedup_entries_per_recipient(&self) -> u64 {
        let l = &self.limits;
        let keep_min = crate::mailbox::ACKED_DEDUP_KEEP_MS.unsigned_abs() / 60_000;
        l.mailbox_items_per_sender
            .saturating_add(u64::from(l.push_burst))
            .saturating_add(u64::from(l.push_per_min).saturating_mul(keep_min))
    }

    /// What to tell the operator when `limits.dedup_per_sender` is under
    /// twice [`Self::dedup_entries_per_recipient`] (pairing-NEW-3). `None`
    /// with the default limits.
    #[must_use]
    pub fn dedup_budget_warning(&self) -> Option<String> {
        let l = &self.limits;
        let floor = self.dedup_entries_per_recipient().saturating_mul(2);
        (l.dedup_per_sender < floor).then(|| {
            format!(
                "limits.dedup_per_sender ({}) is low for these limits; raise it to at least \
                 {floor}: 2 × (mailbox_items_per_sender + push_burst + 60 × push_per_min)",
                l.dedup_per_sender
            )
        })
    }

    /// Check the rules the spec sets on a relay's configuration.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] naming the rule.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: &str| Err(ConfigError::Invalid(m.to_owned()));
        if self.tls.is_none() && !self.listen.ip().is_loopback() {
            return bad(
                "TLS is required except on loopback (relay.md § Connection): set [tls] cert and key, \
                 or listen on loopback behind a reverse proxy that terminates TLS",
            );
        }
        if self.behind_proxy && !self.listen.ip().is_loopback() {
            return bad(
                "behind_proxy believes X-Forwarded-For, so listen must be a loopback address \
                 with the proxy on the same host",
            );
        }
        if self.behind_proxy && self.relay_id == "localhost" {
            return bad(
                "behind_proxy needs relay_id set to the public host name clients dial \
                 (not localhost), or every login fails",
            );
        }
        if self.proxy.trusted != TrustedProxy::None && self.behind_proxy {
            return bad(
                "set either proxy.trusted (client IP from CF-Connecting-IP) or behind_proxy \
                 (from X-Forwarded-For), not both",
            );
        }
        if self.proxy.ranges_file.is_some() && self.proxy.trusted == TrustedProxy::None {
            return bad("proxy.ranges_file needs proxy.trusted");
        }
        if self.tls.is_some() && !cfg!(feature = "tls") {
            return bad("[tls] is set but this binary was built without the `tls` feature");
        }
        if self.relay_id.is_empty() || self.relay_id != self.relay_id.to_ascii_lowercase() {
            return bad("relay_id must be the host name clients dial, in lowercase");
        }
        if self.relay_id == "localhost" && (self.tls.is_some() || !self.listen.ip().is_loopback()) {
            return bad("set relay_id to the public host name clients dial (not \"localhost\")");
        }
        if self.conn_log_days == 0 || self.conn_log_days > 7 {
            return bad(
                "conn_log_days must be 1 to 7 (relay.md § What the relay can and cannot see)",
            );
        }
        let l = &self.limits;
        if l.max_frame < MIN_MAX_FRAME || l.max_frame > 393_216 {
            return bad("limits.max_frame must be 16384 to 393216 (envelope.md § Size limits)");
        }
        if l.max_ttl < 60 || l.max_ttl > 2_592_000 {
            return bad("limits.max_ttl must be 60 to 2592000 seconds");
        }
        if l.push_per_min == 0 || l.push_burst == 0 || l.push_bytes_per_hour == 0 {
            return bad("push limits must be positive");
        }
        if l.mailbox_items_per_sender > l.mailbox_items
            || l.mailbox_bytes_per_sender > l.mailbox_bytes
        {
            return bad("per-sender mailbox shares cannot exceed the mailbox quota");
        }
        if l.fetch_per_min == 0
            || l.ack_per_min == 0
            || l.auth_per_hour == 0
            || l.dedup_per_sender == 0
        {
            return bad(
                "fetch_per_min, ack_per_min, auth_per_hour and dedup_per_sender must be positive",
            );
        }
        if l.max_connections == 0
            || l.max_tls_handshakes == 0
            || l.preauth_per_ip == 0
            || l.upgrades_per_ip_per_min == 0
            || l.control_ops_per_min == 0
        {
            return bad(
                "limits.max_connections, max_tls_handshakes, preauth_per_ip, \
                 upgrades_per_ip_per_min and control_ops_per_min must be positive",
            );
        }
        if self.timeouts.sweep_ms == 0 || self.timeouts.header_ms == 0 {
            return bad("timeouts.sweep_ms and timeouts.header_ms must be positive");
        }
        if self.timeouts.blob_sweep_budget_ms == 0 {
            return bad("timeouts.blob_sweep_budget_ms must be positive");
        }
        self.metrics.validate(self.listen)?;
        self.browser.validate(self.timeouts.idle_ms, &self.limits)?;
        self.stream.validate(l, &self.relay_id)?;
        if self.vitals.enabled {
            self.vitals.validate()?;
            if self.vitals.db.is_some() && self.vitals.db == self.db {
                return bad("vitals.db must not be the relay's own db file");
            }
        }
        self.blobs
            .validate(l, self.db.is_some(), &self.relay_id, self.listen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// N12: `[browser]` takes exact origins as a browser writes them, and
    /// a ping that comes before the idle timer.
    #[test]
    fn browser_origins_and_ping_are_checked() {
        for good in [
            "https://pair.batonly.ai",
            "https://pair.example:8443",
            "http://localhost:5173",
            "http://127.0.0.1:4173",
            "http://[::1]:5173",
        ] {
            let mut c = Config::default();
            c.browser.origins = vec![good.to_owned()];
            c.validate().unwrap_or_else(|e| panic!("{good}: {e}"));
        }
        for bad in [
            "",
            "pair.batonly.ai",
            "https://pair.batonly.ai/",
            "https://pair.batonly.ai/pair",
            "https://Pair.batonly.ai",
            "https://pair.batonly.ai:443",
            "https://pair.batonly.ai:",
            "http://pair.batonly.ai",
            "http://localhost:80",
            "https://user@pair.batonly.ai",
            "https://pair.batonly.ai?x",
            "wss://pair.batonly.ai",
            "null",
            "*",
        ] {
            let mut c = Config::default();
            c.browser.origins = vec![bad.to_owned()];
            assert!(c.validate().is_err(), "{bad:?} accepted");
        }
        let mut c = Config::default();
        c.browser.ping_ms = c.timeouts.idle_ms;
        c.validate().expect("no page listed: the ping is not used");
        c.browser.origins = vec!["https://pair.batonly.ai".to_owned()];
        assert!(c.validate().is_err(), "ping no sooner than idle");
        c.browser.ping_ms = 999;
        assert!(c.validate().is_err());
        c.browser.ping_ms = 1000;
        c.validate().unwrap();
        let mut c = Config::default();
        c.browser.new_devices_per_ipv6_per_hour = 0;
        assert!(c.validate().is_err());
        let c: Config = toml::from_str(
            "[browser]\norigins = [\"https://pair.batonly.ai\"]\nnew_devices_per_ipv4_per_hour = 40\n",
        )
        .unwrap();
        assert!(c.browser.allows("https://pair.batonly.ai"));
        assert!(!c.browser.allows("https://pair.batonly.ai/"));
        assert_eq!(c.browser.new_devices_per_ipv4_per_hour, 40);
        assert_eq!(c.browser.ping_ms, 30_000);
    }

    /// N22 (#1411): a page's file limits are checked once a page may
    /// connect: a positive size that fits a blob sealed, and a lifetime of
    /// a minute to 7 days.
    #[test]
    fn browser_file_limits_are_checked() {
        let c = Config::default();
        assert_eq!(
            c.browser.file_max_bytes,
            batonly_core::file::FRIEND_FILE_MAX_BYTES
        );
        assert_eq!(
            c.blobs.max_total_bytes,
            Some(batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES)
        );
        let mut c = Config::default();
        c.browser.file_max_bytes = 0;
        c.browser.file_max_ttl_secs = 0;
        c.validate()
            .expect("no page listed: the file limits are not used");
        c.browser.origins = vec!["https://pair.batonly.ai".to_owned()];
        assert!(c.validate().is_err(), "zero size");
        c.browser.file_max_bytes = 16 * 1024;
        assert!(c.validate().is_err(), "zero lifetime");
        for (ttl, ok) in [(59, false), (60, true), (604_800, true), (604_801, false)] {
            c.browser.file_max_ttl_secs = ttl;
            assert_eq!(c.validate().is_ok(), ok, "{ttl}");
        }
        c.browser.file_max_ttl_secs = 604_800;
        c.limits.blob_max_size = c.browser.file_max_sealed() - 1;
        assert!(c.validate().is_err(), "sealed file above blob_max_size");
        c.limits.blob_max_size += 1;
        c.validate().unwrap();
        assert_eq!(c.browser.file_ttl_secs(3600), 3600);
        assert_eq!(c.browser.file_ttl_secs(10 * 86_400), 604_800);
    }

    /// X12e: the total storage cap defaults to the Phase 3 aggregate limit
    /// and is never left unlimited with the blob backend on.
    #[test]
    fn blob_total_storage_cap_is_finite_by_default() {
        let mut c = Config::default();
        assert_eq!(
            c.blobs.max_total_bytes,
            Some(batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES)
        );
        c.blobs.backend = BlobBackend::Memory;
        c.validate().unwrap();
        c.blobs.max_total_bytes = None;
        assert!(
            c.validate().is_err(),
            "unlimited total storage was accepted"
        );
        c.blobs.max_total_bytes = Some(c.limits.blob_max_size - 1);
        assert!(c.validate().is_err(), "cap below one blob");
        c.blobs.max_total_bytes = Some(c.limits.blob_max_size);
        c.validate().unwrap();
    }

    /// G22a: the vitals collector is off by default, and its limits are
    /// checked only once it is on.
    #[test]
    fn vitals_are_off_by_default_and_bounded() {
        let c = Config::default();
        assert!(!c.vitals.enabled);
        assert_eq!(c.vitals.retention_days, 90);
        let mut c = Config::default();
        c.vitals.enabled = true;
        c.validate().unwrap();
        for bad in [0, 91] {
            c.vitals.retention_days = bad;
            assert!(c.validate().is_err(), "{bad}");
        }
        c.vitals.retention_days = 90;
        c.vitals.per_install_per_hour = 0;
        assert!(c.validate().is_err());
        c.vitals.enabled = false;
        c.validate().unwrap();
        let from_file: Config = toml::from_str("[vitals]\nenabled = true\nmax_rows = 5\n").unwrap();
        assert!(from_file.vitals.enabled && from_file.vitals.max_rows == 5);
        assert!(toml::from_str::<Config>("[vitals]\nip_log = true\n").is_err());
        // The file sits beside the relay's database unless named.
        let v = VitalsConfig::default();
        assert_eq!(
            v.path(Some(Path::new("/d/relay.db"))),
            Some(PathBuf::from("/d/relay.db.vitals"))
        );
        assert_eq!(v.path(None), None);
    }

    #[test]
    fn defaults_are_valid_and_match_relay_md() {
        let c = Config::default();
        c.validate().unwrap();
        let v = serde_json::to_value(&c.limits).unwrap();
        assert_eq!(v["max_frame"], 393_216);
        assert_eq!(v["max_ttl"], 1_209_600);
        assert_eq!(v["push_bytes_per_hour"], 20_971_520);
        assert_eq!(v["mailbox_bytes"], 104_857_600);
        // mode3.md § 3.4.
        assert_eq!(v["stream_max_open"], 8);
        assert_eq!(v["stream_opens_per_peer_per_hour"], 300);
        assert_eq!(v["stream_bytes_per_hour"], 2_147_483_648_u64);
        assert_eq!(v["stream_pair_bytes_per_hour"], 1_073_741_824);
        assert_eq!(v["stream_rate"], 4_194_304);
        assert_eq!(v["stream_idle_s"], 900);
        assert_eq!(v["stream_rendezvous_s"], 120);
        assert_eq!(v["stream_hold_s"], 300);
        assert_eq!(v["stream_frame_max"], 65_600);
        assert!(c.stream.enabled && c.stream.url.is_none());
    }

    #[test]
    fn default_dedup_budget_is_over_ten_times_the_entries_per_recipient() {
        // pairing-NEW-3: an entry lives while its envelope waits, then at
        // most an hour after an ack, a purge or an expiry. So the entries a
        // sender holds for one recipient are at most its share of that
        // recipient's mailbox plus an hour of its pushes, whatever max_ttl
        // is. With the defaults that is under a tenth of the per-sender cap.
        let l = &Config::default().limits;
        let keep_min = u64::try_from(crate::mailbox::ACKED_DEDUP_KEEP_MS / 60_000).unwrap();
        let hour = u64::from(l.push_burst) + u64::from(l.push_per_min) * keep_min;
        assert_eq!(hour + l.mailbox_items_per_sender, 4_720);
        assert!(hour + l.mailbox_items_per_sender < l.dedup_per_sender / 10);
        let c = Config::default();
        assert_eq!(c.dedup_entries_per_recipient(), 4_720);
        assert_eq!(c.dedup_budget_warning(), None);
    }

    #[test]
    fn a_dedup_budget_under_twice_the_entries_per_recipient_is_warned_about() {
        // pairing-NEW-3: valid, but the operator is told the floor.
        let mut c = Config::default();
        c.limits.mailbox_items_per_sender = 2_000;
        c.limits.push_per_min = 600;
        c.limits.push_burst = 1_000;
        c.validate().unwrap();
        let floor = 2 * (2_000 + 1_000 + 60 * 600);
        assert_eq!(c.dedup_entries_per_recipient() * 2, floor);
        let w = c.dedup_budget_warning().expect("warned");
        assert!(
            w.contains("dedup_per_sender (50000) is low")
                && w.contains(&format!("at least {floor}")),
            "{w}"
        );
        c.limits.dedup_per_sender = floor - 1;
        assert!(c.dedup_budget_warning().is_some());
        c.limits.dedup_per_sender = floor;
        assert_eq!(c.dedup_budget_warning(), None);
        // max_ttl plays no part.
        c.limits.max_ttl = 60;
        assert_eq!(c.dedup_budget_warning(), None);
    }

    #[test]
    fn stream_config_rules() {
        let c = Config::parse(
            "relay_id = \"relay.example.com\"\n[stream]\nenabled = false\n\
             url = \"wss://stream.relay.example.com/v1/stream\"\n\
             [limits]\nstream_max_open = 3\nstream_hold_s = 5\n",
        )
        .unwrap();
        assert!(!c.stream.enabled);
        assert_eq!((c.limits.stream_max_open, c.limits.stream_hold_s), (3, 5));
        assert!(
            Config::parse("[stream]\nurls = \"x\"\n").is_err(),
            "unknown key"
        );
        let base = Config {
            relay_id: "relay.example.com".into(),
            ..Config::default()
        };
        for (url, ok) in [
            ("wss://relay.example.com/v1/stream", true),
            ("wss://stream.relay.example.com/v1/stream", true),
            ("wss://stream.example.com:8443/v1/stream", true),
            ("wss://evil.example.org/v1/stream", false),
            ("ws://stream.example.com/v1/stream", false),
            ("https://stream.example.com/v1/stream", false),
            ("wss://stream.example.com/v1/ws", false),
            ("wss://stream.example.com/v1/stream?x=1", false),
            ("wss://u@stream.example.com/v1/stream", false),
        ] {
            let mut c = base.clone();
            c.stream.url = Some(url.into());
            assert_eq!(c.validate().is_ok(), ok, "{url}");
        }
        let mut c = Config::default();
        c.stream.url = Some("ws://127.0.0.1:9/v1/stream".into());
        assert!(c.validate().is_err(), "another host than relay_id");
        c.relay_id = "127.0.0.1".into();
        c.validate().unwrap();
        for (key, v) in [
            ("stream_max_open", "0"),
            ("stream_opens_per_peer_per_hour", "0"),
            ("stream_idle_s", "0"),
            ("stream_rendezvous_s", "0"),
            ("stream_hold_s", "0"),
            ("stream_idle_s", "3601"),
            ("stream_rendezvous_s", "3601"),
            ("stream_rendezvous_s", "9223372036854775807"),
            ("stream_hold_s", "901"),
            ("stream_frame_max", "100"),
            ("stream_rate", "1000"),
            ("stream_pair_bytes_per_hour", "1000"),
        ] {
            let c = Config::parse(&format!("[limits]\n{key} = {v}\n")).unwrap();
            assert!(c.validate().is_err(), "{key} = {v}");
        }
    }

    #[test]
    fn metrics_listen_is_loopback_only() {
        let c = Config::parse("[metrics]\nlisten = \"127.0.0.1:9464\"\n").unwrap();
        assert_eq!(c.metrics.listen, Some("127.0.0.1:9464".parse().unwrap()));
        c.validate().unwrap();
        assert_eq!(Config::default().metrics.listen, None, "off by default");
        for (addr, why) in [
            ("0.0.0.0:9464", "unspecified"),
            ("[::]:9464", "unspecified v6"),
            ("10.0.0.4:9464", "private but not loopback"),
            ("203.0.113.7:9464", "public"),
            ("127.0.0.1:8443", "the public listener's port"),
        ] {
            let c = Config::parse(&format!("[metrics]\nlisten = \"{addr}\"\n")).unwrap();
            assert!(c.validate().is_err(), "{why}: {addr}");
        }
        let v6 = Config::parse("[metrics]\nlisten = \"[::1]:9464\"\n").unwrap();
        v6.validate().unwrap();
        assert!(
            Config::parse("[metrics]\nbind = \"127.0.0.1:1\"\n").is_err(),
            "unknown key"
        );
    }

    #[test]
    fn plain_ws_off_loopback_is_refused() {
        let c = Config {
            listen: "0.0.0.0:8443".parse().unwrap(),
            relay_id: "relay.example".into(),
            ..Config::default()
        };
        assert!(c.validate().is_err(), "plain ws off loopback");
        // #145 L1: behind_proxy believes X-Forwarded-For, so only on loopback.
        let c = Config {
            behind_proxy: true,
            ..c
        };
        assert!(c.validate().is_err(), "behind_proxy off loopback");
        let c = Config {
            listen: "127.0.0.1:8443".parse().unwrap(),
            ..c
        };
        c.validate().unwrap();
        let v6 = Config {
            listen: "[::1]:8443".parse().unwrap(),
            ..c.clone()
        };
        v6.validate().unwrap();
        let c = Config {
            relay_id: "Relay.Example".into(),
            ..c
        };
        assert!(c.validate().is_err(), "relay_id must be lowercase");
    }

    #[test]
    fn per_ip_and_control_limits() {
        let c = Config::parse(
            "[limits]\npreauth_per_ip = 4\nupgrades_per_ip_per_min = 5\ncontrol_ops_per_min = 6\n",
        )
        .unwrap();
        assert_eq!(
            (
                c.limits.preauth_per_ip,
                c.limits.upgrades_per_ip_per_min,
                c.limits.control_ops_per_min
            ),
            (4, 5, 6)
        );
        let v = serde_json::to_value(&c.limits).unwrap();
        assert_eq!(v["control_ops_per_min"], 6, "advertised in hello");
        assert!(v.get("preauth_per_ip").is_none() && v.get("upgrades_per_ip_per_min").is_none());
        let d = Limits::default();
        assert_eq!(
            (
                d.preauth_per_ip,
                d.upgrades_per_ip_per_min,
                d.control_ops_per_min
            ),
            (32, 60, 60)
        );
        for zero in [
            "preauth_per_ip",
            "upgrades_per_ip_per_min",
            "control_ops_per_min",
        ] {
            let c = Config::parse(&format!("[limits]\n{zero} = 0\n")).unwrap();
            assert!(c.validate().is_err(), "{zero} = 0");
        }
        // A hello from an older relay without control_ops_per_min still parses.
        let mut old = serde_json::to_value(Limits::default()).unwrap();
        old.as_object_mut().unwrap().remove("control_ops_per_min");
        let l: Limits = serde_json::from_value(old).unwrap();
        assert_eq!(l.control_ops_per_min, 60);
    }

    #[test]
    fn blob_config_rules() {
        let mut c = Config::default();
        c.blobs.backend = BlobBackend::S3;
        assert!(c.validate().is_err(), "no endpoint or credentials");
        c.blobs.s3 = S3Config {
            endpoint: "https://acct.r2.cloudflarestorage.com".into(),
            bucket: "batonly-blobs".into(),
            access_key_id: "AKID".into(),
            secret_access_key: Secret::new("s3cr3t"),
            ..S3Config::default()
        };
        c.validate().unwrap();
        for bad in [
            "http://acct.r2.cloudflarestorage.com",
            "https://acct.r2.cloudflarestorage.com/path",
            "https://user@acct.r2.cloudflarestorage.com",
            "https://acct.r2.cloudflarestorage.com/?x=1",
            "ftp://x",
        ] {
            let mut d = c.clone();
            d.blobs.s3.endpoint = bad.into();
            assert!(d.validate().is_err(), "{bad}");
        }
        let mut d = c.clone();
        d.blobs.s3.endpoint = "http://127.0.0.1:9000".into();
        d.validate().unwrap();
        d.db = Some("/tmp/x.db".into());
        assert!(d.validate().is_err(), "blobs.db required with db");
        let text = format!("{c:?}{}", toml::to_string(&c).unwrap());
        assert!(!text.contains("s3cr3t"), "secret leaked: {text}");
        let mut d = c.clone();
        d.limits.blob_max_ttl = d.limits.max_ttl + 1;
        assert!(d.validate().is_err());
        // Memory backend off loopback needs a public URL.
        let mut m = Config {
            listen: "0.0.0.0:8443".parse().unwrap(),
            relay_id: "relay.example".into(),
            tls: Some(TlsConfig {
                cert: "/etc/cert.pem".into(),
                key: "/etc/key.pem".into(),
            }),
            ..Config::default()
        };
        m.blobs.backend = BlobBackend::Memory;
        if cfg!(feature = "tls") {
            assert!(m.validate().is_err());
            m.blobs.public_url = Some("https://relay.example".into());
            m.validate().unwrap();
            // #145: a relay-wide quota below one blob could never be used.
            m.blobs.max_total_bytes = Some(m.limits.blob_max_size - 1);
            assert!(m.validate().is_err());
            m.blobs.max_total_bytes = Some(m.limits.blob_max_size);
            m.validate().unwrap();
        }
        let parsed = Config::parse(
            "[blobs]\nbackend = \"s3\"\n[blobs.s3]\nendpoint = \"https://e.example\"\nbucket = \"bkt\"\n",
        )
        .unwrap();
        assert_eq!(parsed.blobs.backend, BlobBackend::S3);
        assert_eq!(parsed.blobs.s3.region, "auto");
        assert!(Config::parse("[blobs]\nbackend = \"s3\"\nbuckt = \"x\"\n").is_err());
    }

    #[test]
    fn transfer_deadline_grows_with_size_up_to_the_upload_grace() {
        // #200: 60 s plus the size at the slowest rate waited for, capped.
        let b = BlobConfig::default();
        assert_eq!(b.transfer_deadline(0), Duration::from_secs(60));
        assert_eq!(b.transfer_deadline(8 * 1024), Duration::from_secs(61));
        assert_eq!(b.transfer_deadline(8 * 1024 + 1), Duration::from_secs(62));
        assert_eq!(
            b.transfer_deadline(1024 * 1024),
            Duration::from_secs(60 + 128)
        );
        assert_eq!(
            b.transfer_deadline(128 * 1024 * 1024),
            Duration::from_secs(b.upload_grace_secs)
        );
        let short = BlobConfig {
            upload_grace_secs: 1,
            ..BlobConfig::default()
        };
        assert_eq!(short.transfer_deadline(0), Duration::from_secs(1));
        let mut c = Config::default();
        c.blobs.backend = BlobBackend::Memory;
        c.validate().unwrap();
        c.blobs.transfer_min_rate = 0;
        assert!(c.validate().is_err());
        c.blobs.transfer_min_rate = 1;
        c.blobs.max_transfers_per_device = 0;
        assert!(c.validate().is_err());
        c.blobs.max_transfers_per_device = 1;
        c.validate().unwrap();
    }

    #[test]
    fn relay_config_hardening_rules() {
        // #319: a sane minimum grace, and a sweep budget above zero.
        let mut c = Config {
            relay_id: "relay.example".into(),
            blobs: BlobConfig {
                public_url: Some("https://relay.example".into()),
                ..BlobConfig::default()
            },
            ..Config::default()
        };
        c.blobs.backend = BlobBackend::Memory;
        c.blobs.upload_grace_secs = 1;
        assert!(c.validate().is_err(), "grace of 1 s");
        c.blobs.upload_grace_secs = MIN_UPLOAD_GRACE_SECS - 1;
        assert!(c.validate().is_err());
        c.blobs.upload_grace_secs = MIN_UPLOAD_GRACE_SECS;
        c.validate().unwrap();
        c.timeouts.blob_sweep_budget_ms = 0;
        assert!(c.validate().is_err(), "sweep budget 0");
        c.timeouts.blob_sweep_budget_ms = 1;
        c.validate().unwrap();
        // A loopback relay may keep a short grace (tests, local use).
        let mut lo = Config::default();
        lo.blobs.backend = BlobBackend::Memory;
        lo.blobs.upload_grace_secs = 1;
        lo.validate().unwrap();

        // #492: behind_proxy needs a real relay_id.
        let mut p = Config {
            behind_proxy: true,
            ..Config::default()
        };
        assert!(p.validate().is_err(), "behind_proxy with localhost");
        p.relay_id = "relay.example".into();
        p.validate().unwrap();

        // #492: memory backend behind a proxy needs a public URL.
        p.blobs.backend = BlobBackend::Memory;
        assert!(p.validate().is_err(), "no public_url");
        p.blobs.public_url = Some("http://127.0.0.1:8443".into());
        assert!(
            p.validate().is_err(),
            "loopback public_url, public relay_id"
        );
        p.blobs.public_url = Some("https://relay.example".into());
        p.validate().unwrap();
        // Host names compare case-insensitively, as clients do.
        p.blobs.public_url = Some("https://LOCALHOST".into());
        assert!(p.validate().is_err(), "LOCALHOST public_url");
        p.blobs.public_url = Some("https://relay.example".into());
        // A loopback relay_id on a public listen still needs a public_url.
        let mut w = Config {
            listen: "0.0.0.0:8443".parse().unwrap(),
            relay_id: "127.0.0.1".into(),
            ..Config::default()
        };
        w.blobs.backend = BlobBackend::Memory;
        if cfg!(feature = "tls") {
            w.tls = Some(TlsConfig {
                cert: "/etc/cert.pem".into(),
                key: "/etc/key.pem".into(),
            });
            assert!(w.validate().is_err(), "public listen, no public_url");
        }
        // A loopback relay_id may keep a loopback URL, or none.
        let mut l = Config::default();
        l.blobs.backend = BlobBackend::Memory;
        l.validate().unwrap();
        l.blobs.public_url = Some("http://localhost:8443".into());
        l.validate().unwrap();
    }

    #[test]
    fn proxy_config_rules() {
        let c = Config::parse("[proxy]\ntrusted = \"cloudflare\"\n").unwrap();
        assert_eq!(c.proxy.trusted, TrustedProxy::Cloudflare);
        c.validate().unwrap();
        assert!(Config::parse("[proxy]\ntrusted = \"akamai\"\n").is_err());
        assert!(Config::parse("[proxy]\ntrustd = \"cloudflare\"\n").is_err());
        let both = Config {
            behind_proxy: true,
            relay_id: "relay.example".into(),
            ..c.clone()
        };
        assert!(both.validate().is_err(), "proxy.trusted and behind_proxy");
        let mut file_only = Config::default();
        file_only.proxy.ranges_file = Some("/etc/ranges.txt".into());
        assert!(file_only.validate().is_err(), "ranges_file without trusted");
        assert_eq!(Config::default().proxy.trusted, TrustedProxy::None);
    }

    #[test]
    fn toml_file_parses_and_rejects_typos() {
        let c: Config = toml::from_str(
            "listen = \"127.0.0.1:9000\"\nrelay_id = \"relay.example\"\n[limits]\npeers = 10\n",
        )
        .unwrap();
        assert_eq!(c.limits.peers, 10);
        assert_eq!(c.limits.push_burst, 120);
        assert!(Config::parse("lsten = \"127.0.0.1:9000\"").is_err());
        assert!(Config::parse("[limits]\npeer = 3\n").is_err());
        // Server-only limits parse but are not advertised.
        let c = Config::parse("[limits]\nmax_connections = 7\nmax_tls_handshakes = 3\n").unwrap();
        assert_eq!(
            (c.limits.max_connections, c.limits.max_tls_handshakes),
            (7, 3)
        );
        let v = serde_json::to_value(&c.limits).unwrap();
        assert!(v.get("max_connections").is_none() && v.get("max_tls_handshakes").is_none());
        assert_eq!(
            Config::parse("[limits]\npeers = 3\n").unwrap().limits.peers,
            3
        );
    }
}
