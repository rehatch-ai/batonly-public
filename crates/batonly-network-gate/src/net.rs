//! Public-address checks and the resolver/connector seam used by tests.
//!
//! Production always uses [`SystemNet`]: names are resolved by the host's
//! resolver outside the box, every returned address must be publicly
//! routable unicast, and the connection is then made to that vetted numeric
//! address on port 443 without resolving the name again.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use async_trait::async_trait;
use tokio::net::TcpStream;

/// Why an address is not a public unicast destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonPublicReason {
    /// Unspecified or "this network".
    Unspecified,
    /// Loopback (`127.0.0.0/8`, `::1`).
    Loopback,
    /// Private or shared address space.
    Private,
    /// Link-local, including cloud metadata endpoints.
    LinkLocal,
    /// Multicast.
    Multicast,
    /// Documentation, benchmarking, protocol or other reserved space.
    Reserved,
    /// IPv4-mapped, NAT64, 6to4, Teredo or another embedded-IPv4 form.
    Embedded,
    /// Not global unicast.
    NotGlobal,
}

impl NonPublicReason {
    /// Stable machine word for tests and diagnostics.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Loopback => "loopback",
            Self::Private => "private",
            Self::LinkLocal => "link_local",
            Self::Multicast => "multicast",
            Self::Reserved => "reserved",
            Self::Embedded => "embedded",
            Self::NotGlobal => "not_global",
        }
    }
}

/// Returns `None` when `ip` is a public unicast destination, or the reason it
/// is refused.
#[must_use]
pub fn non_public_reason(ip: IpAddr) -> Option<NonPublicReason> {
    match ip {
        IpAddr::V4(ip) => non_public_v4(ip),
        IpAddr::V6(ip) => non_public_v6(ip),
    }
}

/// Whether `ip` is a public unicast destination.
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    non_public_reason(ip).is_none()
}

fn non_public_v4(ip: Ipv4Addr) -> Option<NonPublicReason> {
    let [a, b, c, _] = ip.octets();
    if a == 0 {
        return Some(NonPublicReason::Unspecified);
    }
    if a == 127 {
        return Some(NonPublicReason::Loopback);
    }
    if a == 10
        || (a == 172 && (b & 0xf0) == 16)
        || (a == 192 && b == 168)
        || (a == 100 && (b & 0xc0) == 64)
    {
        return Some(NonPublicReason::Private);
    }
    if a == 169 && b == 254 {
        return Some(NonPublicReason::LinkLocal);
    }
    if (224..=239).contains(&a) {
        return Some(NonPublicReason::Multicast);
    }
    if a >= 240
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b & 0xfe) == 18)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
    {
        return Some(NonPublicReason::Reserved);
    }
    None
}

fn non_public_v6(ip: Ipv6Addr) -> Option<NonPublicReason> {
    let seg = ip.segments();
    if seg == [0, 0, 0, 0, 0, 0, 0, 0] {
        return Some(NonPublicReason::Unspecified);
    }
    if seg == [0, 0, 0, 0, 0, 0, 0, 1] {
        return Some(NonPublicReason::Loopback);
    }
    // IPv4-mapped ::ffff:0:0/96 and IPv4-compatible ::/96.
    if seg[0..6] == [0, 0, 0, 0, 0, 0] || seg[0..6] == [0, 0, 0, 0, 0, 0xffff] {
        return Some(NonPublicReason::Embedded);
    }
    if (seg[0] & 0xfe00) == 0xfc00 {
        return Some(NonPublicReason::Private);
    }
    if (seg[0] & 0xffc0) == 0xfe80 || (seg[0] & 0xffc0) == 0xfec0 {
        return Some(NonPublicReason::LinkLocal);
    }
    if (seg[0] & 0xff00) == 0xff00 {
        return Some(NonPublicReason::Multicast);
    }
    // NAT64 64:ff9b::/96 (and local-use 64:ff9b:1::/48), 6to4 2002::/16 and
    // Teredo 2001::/32 can embed non-public IPv4 destinations.
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        return Some(NonPublicReason::Embedded);
    }
    if seg[0] == 0x2002 {
        return Some(NonPublicReason::Embedded);
    }
    if seg[0] == 0x2001 && seg[1] == 0 {
        return Some(NonPublicReason::Embedded);
    }
    // Only global unicast 2000::/3 is accepted from here on.
    if (seg[0] & 0xe000) != 0x2000 {
        return Some(NonPublicReason::NotGlobal);
    }
    // Documentation (2001:db8::/32, 3fff::/20), benchmarking (2001:2::/48)
    // and ORCHID/ORCHIDv2 (2001:10::/28, 2001:20::/28) are reserved.
    if seg[0] == 0x2001
        && (seg[1] == 0x0db8
            || (seg[1] == 0x0002 && seg[2] == 0)
            || (seg[1] & 0xfff0) == 0x0010
            || (seg[1] & 0xfff0) == 0x0020)
    {
        return Some(NonPublicReason::Reserved);
    }
    if seg[0] == 0x3fff && (seg[1] & 0xf000) == 0 {
        return Some(NonPublicReason::Reserved);
    }
    None
}

/// DNS resolution and plain TCP connections. Tests substitute a fake; the
/// production gate always uses [`SystemNet`].
#[async_trait]
pub(crate) trait Net: Send + Sync {
    /// Resolves a validated hostname to every address the system returns.
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>>;
    /// Connects to exactly one already-vetted numeric address.
    async fn connect(&self, addr: SocketAddr) -> io::Result<TcpStream>;
}

/// The production system resolver and TCP connector.
pub(crate) struct SystemNet;

#[async_trait]
impl Net for SystemNet {
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        Ok(
            tokio::net::lookup_host((host, super::host::ALLOWED_TUNNEL_PORT))
                .await?
                .map(|addr| addr.ip())
                .collect(),
        )
    }

    async fn connect(&self, addr: SocketAddr) -> io::Result<TcpStream> {
        TcpStream::connect(addr).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("test IP")
    }

    #[test]
    fn accepts_public_unicast_ipv4_and_ipv6() {
        for text in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "140.82.112.3",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2606:2800:220:1:248:1893:25c8:1946",
        ] {
            let addr = ip(text);
            assert!(is_public_ip(addr), "{text} should be public");
            assert_eq!(non_public_reason(addr), None, "{text}");
        }
    }

    #[test]
    fn refuses_non_public_ipv4() {
        for (text, reason) in [
            ("0.0.0.0", NonPublicReason::Unspecified),
            ("0.1.2.3", NonPublicReason::Unspecified),
            ("127.0.0.1", NonPublicReason::Loopback),
            ("127.255.255.254", NonPublicReason::Loopback),
            ("10.0.0.1", NonPublicReason::Private),
            ("172.16.0.1", NonPublicReason::Private),
            ("172.31.255.255", NonPublicReason::Private),
            ("192.168.0.1", NonPublicReason::Private),
            ("100.64.0.1", NonPublicReason::Private),
            ("169.254.169.254", NonPublicReason::LinkLocal),
            ("224.0.0.1", NonPublicReason::Multicast),
            ("239.255.255.255", NonPublicReason::Multicast),
            ("240.0.0.1", NonPublicReason::Reserved),
            ("255.255.255.255", NonPublicReason::Reserved),
            ("192.0.2.1", NonPublicReason::Reserved),
            ("192.0.0.8", NonPublicReason::Reserved),
            ("192.88.99.1", NonPublicReason::Reserved),
            ("198.18.0.1", NonPublicReason::Reserved),
            ("198.51.100.1", NonPublicReason::Reserved),
            ("203.0.113.1", NonPublicReason::Reserved),
        ] {
            let addr = ip(text);
            let got = non_public_reason(addr);
            assert_eq!(got, Some(reason), "{text}");
            assert!(!is_public_ip(addr), "{text}");
            assert_ne!(reason.as_str(), "");
        }
    }

    #[test]
    fn refuses_non_public_ipv6() {
        for (text, reason) in [
            ("::", NonPublicReason::Unspecified),
            ("::1", NonPublicReason::Loopback),
            ("::ffff:127.0.0.1", NonPublicReason::Embedded),
            ("::ffff:8.8.8.8", NonPublicReason::Embedded),
            ("64:ff9b::7f00:1", NonPublicReason::Embedded),
            ("2002:7f00:1::", NonPublicReason::Embedded),
            ("2001::1", NonPublicReason::Embedded),
            ("fc00::1", NonPublicReason::Private),
            ("fd12:3456::1", NonPublicReason::Private),
            ("fe80::1", NonPublicReason::LinkLocal),
            ("fec0::1", NonPublicReason::LinkLocal),
            ("ff02::1", NonPublicReason::Multicast),
            ("2001:db8::1", NonPublicReason::Reserved),
            ("2001:2::1", NonPublicReason::Reserved),
            ("2001:10::1", NonPublicReason::Reserved),
            ("2001:20::1", NonPublicReason::Reserved),
            ("3fff::1", NonPublicReason::Reserved),
            ("100::1", NonPublicReason::NotGlobal),
        ] {
            let addr = ip(text);
            let got = non_public_reason(addr);
            assert_eq!(got, Some(reason), "{text}");
            assert!(!is_public_ip(addr), "{text}");
        }
    }
}
