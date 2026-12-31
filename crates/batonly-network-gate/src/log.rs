//! Metadata-only gate log.
//!
//! Only the fields below are ever stored: timestamp, event kind, normalized
//! host, port, decision, stable reason, byte counts and duration. Request
//! headers, paths, query strings, payloads, TLS bytes, tokens and sign-in
//! material never enter this type.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Keep this many recent events in memory for the caller; the file log keeps
/// appending when configured. Enough for one task run's inspection.
const MAX_IN_MEMORY_EVENTS: usize = 8192;

/// What kind of metadata event this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateEventKind {
    /// The gate started listening.
    GateStart,
    /// A connection's `CONNECT` request was decided.
    Request,
    /// A raw tunnel was established.
    TunnelOpen,
    /// A raw tunnel ended.
    TunnelClose,
    /// An allowlisted host could not be reached safely.
    UpstreamRefused,
    /// The gate stopped.
    GateStop,
}

/// Whether a request or upstream attempt was allowed or refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Allowed.
    Allow,
    /// Refused.
    Deny,
}

/// One metadata-only event, also the JSON object written per log line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEvent {
    /// UTC timestamp in RFC 3339 seconds, for example `2026-12-31T05:39:02Z`.
    pub ts: String,
    /// Event kind.
    pub event: GateEventKind,
    /// Normalized host name, or empty when no valid hostname was parsed.
    pub host: String,
    /// TCP port, or zero when none was parsed.
    pub port: u16,
    /// Allow or deny.
    pub decision: Decision,
    /// Stable machine reason.
    pub reason: String,
    /// Bytes copied from the box to upstream, on tunnel close.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_up: Option<u64>,
    /// Bytes copied from upstream to the box, on tunnel close.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_down: Option<u64>,
    /// Tunnel lifetime in milliseconds, on tunnel close.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Copy)]
pub(crate) struct Record<'a> {
    pub event: GateEventKind,
    pub host: &'a str,
    pub port: u16,
    pub decision: Decision,
    pub reason: &'a str,
    pub bytes_up: Option<u64>,
    pub bytes_down: Option<u64>,
    pub duration_ms: Option<u64>,
}

/// Append-only metadata log with a bounded in-memory view.
pub(crate) struct GateLog {
    path: Option<PathBuf>,
    events: Mutex<VecDeque<GateEvent>>,
}

impl GateLog {
    pub(crate) fn memory() -> Self {
        Self {
            path: None,
            events: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn file(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        // Create the file now with owner-only permissions (on Unix), so a
        // later append opens the existing private file.
        drop(open_append(&path)?);
        Ok(Self {
            path: Some(path),
            events: Mutex::new(VecDeque::new()),
        })
    }

    pub(crate) fn clear(&self) {
        lock(&self.events).clear();
    }

    pub(crate) fn record(&self, record: Record<'_>) -> GateEvent {
        let event = GateEvent {
            ts: utc_timestamp(),
            event: record.event,
            host: record.host.to_owned(),
            port: record.port,
            decision: record.decision,
            reason: record.reason.to_owned(),
            bytes_up: record.bytes_up,
            bytes_down: record.bytes_down,
            duration_ms: record.duration_ms,
        };
        {
            let mut events = lock(&self.events);
            if events.len() == MAX_IN_MEMORY_EVENTS {
                events.pop_front();
            }
            events.push_back(event.clone());
        }
        if let Some(path) = &self.path
            && let Ok(mut line) = serde_json::to_vec(&event)
        {
            line.push(b'\n');
            if let Ok(mut file) = open_append(path) {
                let _ = file.write_all(&line);
            }
        }
        event
    }

    pub(crate) fn events(&self) -> Vec<GateEvent> {
        lock(&self.events).iter().cloned().collect()
    }

    pub(crate) fn refusals(&self) -> Vec<GateEvent> {
        lock(&self.events)
            .iter()
            .filter(|event| event.decision == Decision::Deny)
            .cloned()
            .collect()
    }

    pub(crate) fn refused_hosts(&self) -> Vec<String> {
        let events = lock(&self.events);
        let mut hosts: Vec<String> = Vec::new();
        for event in events.iter() {
            if event.decision == Decision::Deny
                && !event.host.is_empty()
                && !hosts.contains(&event.host)
            {
                hosts.push(event.host.clone());
            }
        }
        hosts
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

fn utc_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let day_seconds = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3600;
    let minute = (day_seconds % 3600) / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Converts days since 1970-01-01 to (year, month, day) in the proleptic
/// Gregorian calendar (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u32::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::GateEventKind::{GateStart, Request};
    use serde_json::Value;

    #[test]
    fn timestamp_is_rfc3339_utc_shape() {
        let ts = utc_timestamp();
        assert_eq!(ts.len(), 20, "{ts}");
        assert!(ts.ends_with('Z'), "{ts}");
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], "T");
    }

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
    }

    #[test]
    fn file_log_is_metadata_only_and_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("gate.jsonl");
        let log = GateLog::file(path.clone()).unwrap();
        let event = log.record(Record {
            event: GateStart,
            host: "",
            port: 43210,
            decision: Decision::Allow,
            reason: "started",
            bytes_up: None,
            bytes_down: None,
            duration_ms: None,
        });
        assert_eq!(event.event, GateStart);
        log.record(Record {
            event: Request,
            host: "evil.example",
            port: 443,
            decision: Decision::Deny,
            reason: "host_not_allowlisted",
            bytes_up: None,
            bytes_down: None,
            duration_ms: None,
        });
        assert_eq!(log.refused_hosts(), vec!["evil.example".to_owned()]);
        assert_eq!(log.refusals().len(), 1);
        assert_eq!(log.events().len(), 2);
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["event"], "gate_start");
        assert_eq!(first["port"], 43210);
        assert!(first.get("bytes_up").is_none());
        let allowed_keys = [
            "ts",
            "event",
            "host",
            "port",
            "decision",
            "reason",
            "bytes_up",
            "bytes_down",
            "duration_ms",
        ];
        for line in &lines {
            let value: Value = serde_json::from_str(line).unwrap();
            for key in value.as_object().unwrap().keys() {
                assert!(allowed_keys.contains(&key.as_str()), "unexpected key {key}");
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn clear_drops_in_memory_history() {
        let log = GateLog::memory();
        log.record(Record {
            event: Request,
            host: "evil.example",
            port: 443,
            decision: Decision::Deny,
            reason: "host_not_allowlisted",
            bytes_up: None,
            bytes_down: None,
            duration_ms: None,
        });
        assert_eq!(log.events().len(), 1);
        log.clear();
        assert_eq!(log.events().len(), 0);
    }
}
