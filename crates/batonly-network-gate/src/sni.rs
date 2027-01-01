//! Fail-closed TLS `ClientHello` SNI check.
//!
//! The gate pins the destination IP to the allowlisted `CONNECT` host, but a
//! shared CDN front can serve other origins at that same address. Before any
//! tunnel byte is forwarded upstream, the gate reads the client's first TLS
//! `ClientHello` (including a `ClientHello` fragmented across TCP reads or
//! TLS records) and requires one exact, normalized `server_name` extension
//! matching the `CONNECT` host. Missing, malformed, duplicated or mismatched
//! SNI is refused, and non-TLS bytes are refused; nothing read from the client
//! is forwarded until the check passes.
//!
//! Residual (known-defects): only the initial plaintext `ClientHello` is
//! checked. The gate does not terminate TLS, so encrypted HTTP/1.1 `Host` or
//! HTTP/2 `:authority` inside an accepted connection, later TLS 1.2
//! renegotiation `ClientHello`s, post-handshake messages, and an ECH inner
//! `server_name` (only the outer name is visible) are not inspected. This
//! closes the shared-front SNI mismatch; any origin a provider serves on the
//! same SNI-matched TLS endpoint depends on that provider's own SNI/virtual-host
//! binding rather than a second gate-visible name.

use std::io;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::host::normalize_host;

const TLS_HANDSHAKE_CONTENT_TYPE: u8 = 0x16;
const TLS_CLIENT_HELLO_TYPE: u8 = 0x01;
const TLS_SERVER_NAME_EXTENSION: u16 = 0x0000;
const TLS_SERVER_NAME_HOST_NAME: u8 = 0x00;
const MAX_TLS_RECORD_PAYLOAD: usize = 16_384;

/// Why the client's initial TLS hello was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientHelloError {
    /// The first bytes are not a plausible TLS handshake record.
    NonTls,
    /// The record, handshake or `ClientHello` layout is invalid or truncated.
    Malformed,
    /// The `ClientHello` exceeds the gate's bounded read limit.
    TooLarge,
    /// A valid `ClientHello` has no SNI extension.
    MissingSni,
    /// The SNI extension or name is duplicated, malformed or not a plain DNS name.
    InvalidSni,
}

impl ClientHelloError {
    /// Stable metadata-log reason for the refusal.
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::NonTls => "non_tls",
            Self::Malformed => "malformed_client_hello",
            Self::TooLarge => "client_hello_too_large",
            Self::MissingSni => "missing_sni",
            Self::InvalidSni => "invalid_sni",
        }
    }
}

/// The initial TLS `ClientHello` bytes, ready to forward only after the SNI check.
pub(crate) struct CheckedClientHello {
    pub(crate) raw: Vec<u8>,
    pub(crate) server_name: String,
}

/// Reads TLS handshake records until the first `ClientHello` is complete and
/// returns its raw record bytes plus the normalized SNI host name.
pub(crate) async fn read_client_hello<R: AsyncRead + Unpin>(
    stream: &mut R,
    max_bytes: usize,
) -> Result<CheckedClientHello, ClientHelloError> {
    let mut raw = Vec::new();
    let mut handshake = Vec::new();
    loop {
        let mut header = [0u8; 5];
        stream
            .read_exact(&mut header)
            .await
            .map_err(map_read_error)?;
        if header[0] != TLS_HANDSHAKE_CONTENT_TYPE {
            return Err(ClientHelloError::NonTls);
        }
        if header[1] != 0x03 || header[2] > 0x04 {
            return Err(ClientHelloError::NonTls);
        }
        let record_len = usize::from(u16::from_be_bytes([header[3], header[4]]));
        if record_len == 0 {
            return Err(ClientHelloError::Malformed);
        }
        if record_len > MAX_TLS_RECORD_PAYLOAD {
            return Err(ClientHelloError::TooLarge);
        }
        if raw.len().saturating_add(5 + record_len) > max_bytes {
            return Err(ClientHelloError::TooLarge);
        }
        let mut payload = vec![0u8; record_len];
        stream
            .read_exact(&mut payload)
            .await
            .map_err(map_read_error)?;
        raw.extend_from_slice(&header);
        raw.extend_from_slice(&payload);
        handshake.extend_from_slice(&payload);

        if let Some(first) = handshake.first()
            && *first != TLS_CLIENT_HELLO_TYPE
        {
            return Err(ClientHelloError::Malformed);
        }
        if handshake.len() >= 4 {
            let hello_len = (usize::from(handshake[1]) << 16)
                | (usize::from(handshake[2]) << 8)
                | usize::from(handshake[3]);
            if hello_len.saturating_add(4) > max_bytes {
                return Err(ClientHelloError::TooLarge);
            }
            if handshake.len() >= 4 + hello_len {
                let server_name = parse_client_hello_body(&handshake[4..4 + hello_len])?;
                return Ok(CheckedClientHello { raw, server_name });
            }
        }
    }
}

fn map_read_error(_error: io::Error) -> ClientHelloError {
    ClientHelloError::Malformed
}

fn parse_client_hello_body(body: &[u8]) -> Result<String, ClientHelloError> {
    let mut cursor = Cursor::new(body);
    let legacy_version = cursor.read_u16()?;
    if legacy_version >> 8 != 0x03 || (legacy_version & 0xff) > 0x04 {
        return Err(ClientHelloError::Malformed);
    }
    cursor.skip(32)?; // random
    let session_id_len = usize::from(cursor.read_u8()?);
    if session_id_len > 32 {
        return Err(ClientHelloError::Malformed);
    }
    cursor.skip(session_id_len)?;

    let cipher_suites_len = usize::from(cursor.read_u16()?);
    if cipher_suites_len < 2 || cipher_suites_len % 2 != 0 {
        return Err(ClientHelloError::Malformed);
    }
    cursor.skip(cipher_suites_len)?;

    let compression_methods_len = usize::from(cursor.read_u8()?);
    if compression_methods_len == 0 {
        return Err(ClientHelloError::Malformed);
    }
    cursor.skip(compression_methods_len)?;

    if cursor.remaining() == 0 {
        return Err(ClientHelloError::MissingSni);
    }
    let extensions_len = usize::from(cursor.read_u16()?);
    if cursor.remaining() != extensions_len {
        return Err(ClientHelloError::Malformed);
    }
    let extensions = cursor.take(extensions_len)?;

    let mut extensions_cursor = Cursor::new(extensions);
    let mut seen_sni = false;
    let mut server_name = None;
    while extensions_cursor.remaining() > 0 {
        let extension_type = extensions_cursor.read_u16()?;
        let item_len = usize::from(extensions_cursor.read_u16()?);
        let extension_data = extensions_cursor.take(item_len)?;
        if extension_type == TLS_SERVER_NAME_EXTENSION {
            if seen_sni {
                return Err(ClientHelloError::InvalidSni);
            }
            seen_sni = true;
            server_name = Some(parse_server_name_extension(extension_data)?);
        }
    }
    if !seen_sni {
        return Err(ClientHelloError::MissingSni);
    }
    server_name.ok_or(ClientHelloError::MissingSni)
}

fn parse_server_name_extension(data: &[u8]) -> Result<String, ClientHelloError> {
    let mut cursor = Cursor::new(data);
    let list_len = usize::from(
        cursor
            .read_u16()
            .map_err(|_| ClientHelloError::InvalidSni)?,
    );
    if list_len == 0 || cursor.remaining() != list_len {
        return Err(ClientHelloError::InvalidSni);
    }
    let mut entries = Cursor::new(
        cursor
            .take(list_len)
            .map_err(|_| ClientHelloError::InvalidSni)?,
    );
    let mut name = None;
    while entries.remaining() > 0 {
        if name.is_some() {
            return Err(ClientHelloError::InvalidSni);
        }
        let name_type = entries
            .read_u8()
            .map_err(|_| ClientHelloError::InvalidSni)?;
        let name_len = usize::from(
            entries
                .read_u16()
                .map_err(|_| ClientHelloError::InvalidSni)?,
        );
        if name_type != TLS_SERVER_NAME_HOST_NAME || name_len == 0 {
            return Err(ClientHelloError::InvalidSni);
        }
        let raw_name = entries
            .take(name_len)
            .map_err(|_| ClientHelloError::InvalidSni)?;
        let text = std::str::from_utf8(raw_name).map_err(|_| ClientHelloError::InvalidSni)?;
        let normalized = normalize_host(text).map_err(|_| ClientHelloError::InvalidSni)?;
        name = Some(normalized);
    }
    name.ok_or(ClientHelloError::InvalidSni)
}

/// Small bounds-checked reader over one byte slice.
struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn remaining(&self) -> usize {
        self.bytes.len()
    }

    fn read_u8(&mut self) -> Result<u8, ClientHelloError> {
        let Some((first, rest)) = self.bytes.split_first() else {
            return Err(ClientHelloError::Malformed);
        };
        self.bytes = rest;
        Ok(*first)
    }

    fn read_u16(&mut self) -> Result<u16, ClientHelloError> {
        let chunk = self.take(2)?;
        Ok(u16::from_be_bytes([chunk[0], chunk[1]]))
    }

    fn skip(&mut self, len: usize) -> Result<(), ClientHelloError> {
        self.take(len).map(|_| ())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ClientHelloError> {
        if len > self.bytes.len() {
            return Err(ClientHelloError::Malformed);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }
}

#[cfg(test)]
pub(crate) fn test_client_hello(sni: Option<&str>) -> Vec<u8> {
    let message = test_client_hello_message(sni);
    let mut record = vec![TLS_HANDSHAKE_CONTENT_TYPE, 0x03, 0x01];
    record.extend_from_slice(&u16::try_from(message.len()).unwrap().to_be_bytes());
    record.extend_from_slice(&message);
    record
}

#[cfg(test)]
pub(crate) fn test_client_hello_split_records(sni: Option<&str>, split_at: usize) -> Vec<u8> {
    let message = test_client_hello_message(sni);
    let split_at = split_at.min(message.len());
    let mut out = Vec::new();
    for part in [&message[..split_at], &message[split_at..]] {
        if part.is_empty() {
            continue;
        }
        out.extend_from_slice(&[TLS_HANDSHAKE_CONTENT_TYPE, 0x03, 0x01]);
        out.extend_from_slice(&u16::try_from(part.len()).unwrap().to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

#[cfg(test)]
fn test_client_hello_message(sni: Option<&str>) -> Vec<u8> {
    let body = test_client_hello_body(sni);
    let mut message = vec![TLS_CLIENT_HELLO_TYPE];
    message.extend_from_slice(&[
        u8::try_from(body.len() >> 16).unwrap(),
        u8::try_from((body.len() >> 8) & 0xff).unwrap(),
        u8::try_from(body.len() & 0xff).unwrap(),
    ]);
    message.extend_from_slice(&body);
    message
}

#[cfg(test)]
pub(crate) fn test_client_hello_body(sni: Option<&str>) -> Vec<u8> {
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(&[0u8; 32]); // random
    body.push(0); // session id
    body.extend_from_slice(&[0x00, 0x02, 0x13, 0x01]); // one cipher suite
    body.extend_from_slice(&[0x01, 0x00]); // one compression method
    let mut extensions = Vec::new();
    if let Some(name) = sni {
        let name = name.as_bytes();
        let list_len = 1 + 2 + name.len();
        extensions.extend_from_slice(&TLS_SERVER_NAME_EXTENSION.to_be_bytes());
        extensions.extend_from_slice(&u16::try_from(list_len + 2).unwrap().to_be_bytes());
        extensions.extend_from_slice(&u16::try_from(list_len).unwrap().to_be_bytes());
        extensions.push(TLS_SERVER_NAME_HOST_NAME);
        extensions.extend_from_slice(&u16::try_from(name.len()).unwrap().to_be_bytes());
        extensions.extend_from_slice(name);
    }
    body.extend_from_slice(&u16::try_from(extensions.len()).unwrap().to_be_bytes());
    body.extend_from_slice(&extensions);
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sni_case_insensitively_and_normalizes_trailing_dot() {
        let hello = test_client_hello(Some("API.Anthropic.COM."));
        let body = &hello[9..];
        assert_eq!(parse_client_hello_body(body).unwrap(), "api.anthropic.com");
    }

    #[test]
    fn refuses_missing_and_malformed_sni() {
        assert_eq!(
            parse_client_hello_body(&test_client_hello_body(None)).unwrap_err(),
            ClientHelloError::MissingSni
        );
        for bad in [
            "",
            "localhost",
            "127.0.0.1",
            "a b.com",
            "xn--",
            "api.anthropic.com:443",
        ] {
            let body = test_client_hello_body(Some(bad));
            assert_eq!(
                parse_client_hello_body(&body).unwrap_err(),
                ClientHelloError::InvalidSni,
                "{bad:?}"
            );
        }
    }
}
