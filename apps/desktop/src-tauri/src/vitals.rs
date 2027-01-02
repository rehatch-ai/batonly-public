//! Opt-in beta usage vitals (G22b #1228, from #1225). Off until the person
//! says yes once, in plain words, with the exact list of what is sent.
//!
//! What can leave the app is one fixed [`Event`] enum: a name, and for three
//! events one small number or one code. Every body is exactly the five fields
//! `{event, install_id, app_version, os, ts}` (G22a); the step or code is
//! written into the event string (`setup_step_reached:3`,
//! `setup_failed:code`, `crash:panic`), a `setup_failed` code is one of the
//! collector's list or `other`, and `ts` is the hour. There is no free-text
//! field: nothing about a task, an agent, a path, a device or a pair name can
//! be in an event. The install id is 32 random hex characters made at the
//! first yes (not derived from this computer) and is dropped when the person
//! says no or resets it.
//!
//! Sending is `POST https://relay.batonly.ai/v1/vitals` (G22a) from the
//! app's own client (https only, no redirect followed), within a few seconds,
//! off the UI path, with no retry: an event that cannot be sent is dropped,
//! and at most [`PENDING_MAX`] are in flight. Every event handed to the
//! network is kept (the last [`SENT_KEEP`]) in `vitals.json` in the data
//! directory exactly as handed, with what came back, for the "What was sent"
//! list. A no or a reset must be written down (or the file removed) before it
//! is reported; if that fails, nothing is sent until a later change is saved.
//! A queued event (an update) is taken once at the next start, so an offline
//! start does not send it again at every later one. Nothing here is read by
//! anything else.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Runtime, State};

use crate::billing::IpcError;

/// Where events go (G22a).
pub(crate) const ENDPOINT: &str = "https://relay.batonly.ai/v1/vitals";
const FILE: &str = "vitals.json";
/// Marker the panic hook leaves; the next start reports it once (as `crash`).
const CRASH_FILE: &str = "vitals-crash";
const SENT_KEEP: usize = 100;
const PENDING_MAX: usize = 50;
const WITHIN: Duration = Duration::from_secs(5);
const DAY: u64 = 86_400;
const CODE_MAX: usize = 40;

/// A short machine code: `[a-z0-9_]`, 1 to 40 characters. Not free text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Code(String);

impl Code {
    pub(crate) fn new(s: &str) -> Option<Self> {
        let ok = !s.is_empty()
            && s.len() <= CODE_MAX
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        ok.then(|| Self(s.to_owned()))
    }
}

impl<'de> Deserialize<'de> for Code {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::new(&s).ok_or_else(|| serde::de::Error::custom("not a code"))
    }
}

/// The codes G22a counts for `setup_failed` (the vector's
/// `code_events.setup_failed`); any other code is sent as `other`, so no
/// string a runtime or a connector made can leave the computer.
pub(crate) const SETUP_FAILED_CODES: [&str; 11] = [
    "relay_unreachable",
    "pairing_in_progress",
    "connector_stopped",
    "app_location",
    "existing_connector",
    "key_missing",
    "key_rejected",
    "runtime_not_found",
    "service_failed",
    "pair_ended",
    "cancelled",
];

impl Code {
    /// A `setup_failed` code: one of the list, else `other`.
    pub(crate) fn setup_failed(s: &str) -> Self {
        let known = SETUP_FAILED_CODES.contains(&s);
        Self(if known { s } else { "other" }.to_owned())
    }
}

/// The fixed list of events (the same as G22a's allow-list).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Event {
    AppOpened,
    SetupStepReached {
        step: u8,
    },
    SetupCompleted,
    SetupFailed {
        code: Code,
    },
    PairCompleted,
    FirstTaskReceived,
    #[serde(rename = "sharing_on_day_7")]
    SharingOnDay7,
    UpdateInstalled,
    Crash {
        code: Code,
    },
}

impl Event {
    /// The event as the allow-list names it, and its one detail (a step or
    /// a code), if it has one.
    fn parts(&self) -> (&'static str, Option<(&'static str, Value)>) {
        match self {
            Self::AppOpened => ("app_opened", None),
            Self::SetupStepReached { step } => ("setup_step_reached", Some(("step", json!(step)))),
            Self::SetupCompleted => ("setup_completed", None),
            Self::SetupFailed { code } => ("setup_failed", Some(("code", json!(code.0)))),
            Self::PairCompleted => ("pair_completed", None),
            Self::FirstTaskReceived => ("first_task_received", None),
            Self::SharingOnDay7 => ("sharing_on_day_7", None),
            Self::UpdateInstalled => ("update_installed", None),
            Self::Crash { code } => ("crash", Some(("code", json!(code.0)))),
        }
    }

    /// The event as the collector's allow-list writes it (G22a): the plain
    /// name, or `name:detail` (`setup_step_reached:3`, `setup_failed:code`,
    /// `crash:code`). The body has no other field for it.
    fn wire(&self) -> String {
        match self.parts() {
            (name, None) => name.to_owned(),
            (name, Some((_, Value::String(code)))) => format!("{name}:{code}"),
            (name, Some((_, other))) => format!("{name}:{other}"),
        }
    }

    /// The event a wire string names (the vector test reads it back).
    #[cfg(test)]
    fn from_wire(w: &str) -> Option<Self> {
        let (name, detail) = w.split_once(':').map_or((w, None), |(a, b)| (a, Some(b)));
        let v = match detail {
            None => json!({"event": name}),
            Some(d) if name == "setup_step_reached" => {
                json!({"event": name, "step": d.parse::<u8>().ok()?})
            }
            Some(d) => json!({"event": name, "code": d}),
        };
        serde_json::from_value(v).ok()
    }

    /// Whether the event may be as it is (a step is 1 to 6).
    fn valid(&self) -> bool {
        !matches!(self, Self::SetupStepReached { step } if !(1..=6).contains(step))
    }
}

/// What this build says about the computer: the OS family only, as the
/// collector knows it. Another OS sends nothing.
fn os_family() -> Option<&'static str> {
    match std::env::consts::OS {
        "macos" => Some("macos"),
        "windows" => Some("windows"),
        "linux" => Some("linux"),
        _ => None,
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A random install id: 16 random bytes as 32 lowercase hex characters, the
/// form the collector takes. Not made from anything about this computer.
/// `None` if the system has no random source (then there is no yes).
fn new_install_id() -> Option<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).ok()?;
    Some(b.iter().fold(String::new(), |mut a, x| {
        use std::fmt::Write as _;
        let _ = write!(a, "{x:02x}");
        a
    }))
}

/// The body of one event, exactly as it is sent and kept: the five
/// documented fields and no others (G22a). `None` on an OS the collector
/// does not know.
fn body(event: &Event, install_id: &str, ts: u64) -> Option<Value> {
    // The collector keeps the hour; the hour is all that is sent.
    let ts = ts - ts % 3600;
    Some(body_with(
        event,
        install_id,
        env!("CARGO_PKG_VERSION"),
        os_family()?,
        ts,
    ))
}

fn body_with(event: &Event, install_id: &str, app_version: &str, os: &str, ts: u64) -> Value {
    json!({
        "event": event.wire(),
        "install_id": install_id,
        "app_version": app_version,
        "os": os,
        "ts": ts,
    })
}

/// The words of the question the person answered. A later build that adds or
/// changes an event raises this, and an older yes then asks again (nothing is
/// sent under it).
const CONSENT_VERSION: u32 = 1;

/// What happened to one event that was handed to the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    /// On its way (or the app ended first): the answer is not known.
    Tried,
    /// The collector answered with a success.
    Accepted,
    /// The collector answered, but not with a success (it may be off).
    Refused,
    /// No answer: offline, a timeout or a lost answer. It may have arrived.
    NoAnswer,
}

/// One row of "What was sent": the body exactly as it was handed to the
/// network, and what came back.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SentRow {
    body: Value,
    outcome: Outcome,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Saved {
    /// The person has said yes or no once (to the question of `consent`).
    asked: bool,
    enabled: bool,
    #[serde(default)]
    consent: u32,
    install_id: Option<String>,
    opted_in_at: Option<u64>,
    day7_sent: bool,
    /// Events that could not be sent before a restart (an update): sent at
    /// the next start.
    pending: Vec<PendingEvent>,
    /// The last events handed to the network, exactly as handed, oldest first.
    sent: VecDeque<SentRow>,
}

impl Saved {
    /// A no: asked, off, nothing else kept.
    fn declined() -> Self {
        Self {
            asked: true,
            consent: CONSENT_VERSION,
            ..Self::default()
        }
    }

    /// What was read from disk, if it is sane: an id that is 32 lowercase
    /// hex, at most [`SENT_KEEP`] rows, the question of this build. A row
    /// that was still on its way when the app ended is "no answer".
    fn checked(mut self) -> Option<Self> {
        if self.consent != CONSENT_VERSION {
            return None;
        }
        if self.enabled && !self.install_id.as_deref().is_some_and(is_install_id) {
            return None;
        }
        if self
            .install_id
            .as_deref()
            .is_some_and(|i| !is_install_id(i))
        {
            return None;
        }
        while self.sent.len() > SENT_KEEP {
            self.sent.pop_front();
        }
        self.pending.truncate(PENDING_MAX);
        for r in &mut self.sent {
            if r.outcome == Outcome::Tried {
                r.outcome = Outcome::NoAnswer;
            }
        }
        Some(self)
    }
}

fn is_install_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct PendingEvent(Value);

/// The change could not be written down, so it is not known to hold.
#[derive(Debug)]
pub(crate) struct NotSaved;

/// The client that sends events: https only, no redirect of any kind (an
/// answer that redirects is a refusal; the id is never re-posted elsewhere),
/// no cookie, a fixed agent, `WITHIN` for the whole request.
fn vitals_client(https_only: bool) -> Result<reqwest::Client, String> {
    crate::updates::fetch::vitals_builder(WITHIN)
        .redirect(reqwest::redirect::Policy::none())
        .https_only(https_only)
        .build()
        .map_err(|e| e.to_string())
}

/// Takes the event off the in-flight count and the handle list when its
/// task ends, however it ends (an abort drops it too).
struct InFlight {
    vitals: Arc<Vitals>,
    key: u64,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.vitals.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.vitals
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

/// The vitals of this app: the persisted state and the sender.
pub(crate) struct Vitals {
    dir: PathBuf,
    state: Mutex<Saved>,
    in_flight: AtomicUsize,
    next_key: AtomicU64,
    handles: Mutex<HashMap<u64, tauri::async_runtime::JoinHandle<()>>>,
    /// A no or a reset could not be written down: nothing is sent until a
    /// later change is saved (the file may still say yes).
    blocked: AtomicBool,
    /// `app_opened` was already handed to the network this session (at
    /// launch, or on the first yes): a later yes does not send it again.
    app_opened_sent: AtomicBool,
    /// Where events go; `ENDPOINT` unless a test says otherwise.
    url: String,
    client: Option<reqwest::Client>,
}

impl Vitals {
    pub(crate) fn open(dir: &Path) -> Self {
        let state = std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
            .and_then(Saved::checked)
            .unwrap_or_default();
        Self {
            dir: dir.to_path_buf(),
            state: Mutex::new(state),
            in_flight: AtomicUsize::new(0),
            next_key: AtomicU64::new(0),
            handles: Mutex::default(),
            blocked: AtomicBool::new(false),
            app_opened_sent: AtomicBool::new(false),
            url: ENDPOINT.to_owned(),
            client: vitals_client(true).ok(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Write `s` (to a temporary file, then over the real one) and read it
    /// back: `Err` unless the file now holds exactly it.
    fn save(&self, s: &Saved) -> Result<(), NotSaved> {
        let bytes = serde_json::to_vec(s).map_err(|_| NotSaved)?;
        let tmp = self.dir.join(format!("{FILE}.tmp"));
        let real = self.dir.join(FILE);
        write_private(&tmp, &bytes).map_err(|_| NotSaved)?;
        std::fs::rename(&tmp, &real).map_err(|_| NotSaved)?;
        match std::fs::read(&real) {
            Ok(back) if back == bytes => Ok(()),
            _ => Err(NotSaved),
        }
    }

    /// Stop what is on its way: a no or a reset must not leave a request
    /// that carries the id that was just dropped.
    fn abort_in_flight(&self) {
        let all: Vec<_> = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .collect();
        for (_, h) in all {
            h.abort();
        }
    }

    /// `{asked, enabled, sent}` for the window: what was handed to the
    /// network, exactly, each with its outcome.
    pub(crate) fn status(&self) -> Value {
        let s = self.lock();
        json!({
            "asked": s.asked,
            "enabled": s.enabled && !self.blocked.load(Ordering::SeqCst),
            "sent": s.sent,
        })
    }

    /// The person's yes or no. A yes makes the random install id; a no
    /// drops it and the list with it. Either is shown only if it was written
    /// down: a no whose file cannot be written (or removed) keeps sending
    /// off in memory and says so.
    ///
    /// # Errors
    ///
    /// [`NotSaved`]: a yes changes nothing; a no leaves sending off.
    pub(crate) fn set_enabled(&self, on: bool) -> Result<(), NotSaved> {
        let mut s = self.lock();
        if on {
            let mut next = s.clone();
            next.asked = true;
            next.enabled = true;
            next.consent = CONSENT_VERSION;
            if next.install_id.is_none() {
                next.install_id = Some(new_install_id().ok_or(NotSaved)?);
                next.opted_in_at = Some(now());
                next.day7_sent = false;
            }
            self.save(&next)?;
            *s = next;
            self.blocked.store(false, Ordering::SeqCst);
            Ok(())
        } else {
            *s = Saved::declined();
            self.erase(&s)
        }
    }

    /// A new random install id; what was sent under the old one is dropped.
    ///
    /// # Errors
    ///
    /// [`NotSaved`]: sending is off until it is fixed.
    pub(crate) fn reset_id(&self) -> Result<(), NotSaved> {
        let mut s = self.lock();
        if !s.enabled {
            return Ok(());
        }
        let Some(id) = new_install_id() else {
            return Err(NotSaved);
        };
        let mut next = s.clone();
        next.install_id = Some(id);
        next.opted_in_at = Some(now());
        next.day7_sent = false;
        next.sent.clear();
        next.pending.clear();
        // The old id must be gone from the file before the new one is used;
        // until it is, nothing is sent.
        self.abort_in_flight();
        if self.save(&next).is_ok() {
            *s = next;
            self.blocked.store(false, Ordering::SeqCst);
            Ok(())
        } else {
            *s = Saved::declined();
            self.erase(&s)?;
            Err(NotSaved)
        }
    }

    /// Write the declined state; failing that, remove the file; failing
    /// that, sending stays blocked (the file may still say yes).
    fn erase(&self, declined: &Saved) -> Result<(), NotSaved> {
        self.abort_in_flight();
        if self.save(declined).is_ok() {
            self.blocked.store(false, Ordering::SeqCst);
            return Ok(());
        }
        let _ = std::fs::remove_file(self.dir.join(FILE));
        let _ = std::fs::remove_file(self.dir.join(format!("{FILE}.tmp")));
        if self.dir.join(FILE).exists() {
            self.blocked.store(true, Ordering::SeqCst);
        }
        Err(NotSaved)
    }

    /// The body for `event` if the person said yes and the state is known.
    fn prepare(&self, event: &Event) -> Option<Value> {
        if !event.valid() || self.blocked.load(Ordering::SeqCst) {
            return None;
        }
        let s = self.lock();
        let id = s.install_id.as_deref().filter(|_| s.enabled)?;
        body(event, id, now())
    }

    /// The row for an event is made when it is handed to the network.
    fn note_tried(&self, b: &Value) {
        let mut s = self.lock();
        if !s.enabled || s.install_id.as_deref() != b.get("install_id").and_then(Value::as_str) {
            return;
        }
        s.sent.push_back(SentRow {
            body: b.clone(),
            outcome: Outcome::Tried,
        });
        while s.sent.len() > SENT_KEEP {
            s.sent.pop_front();
        }
        let _ = self.save(&s);
    }

    /// What came back for `b`. Said no (or reset) meanwhile: no row is left.
    fn note_outcome(&self, b: &Value, outcome: Outcome) {
        let mut s = self.lock();
        if let Some(r) = s
            .sent
            .iter_mut()
            .rev()
            .find(|r| r.outcome == Outcome::Tried && r.body == *b)
        {
            r.outcome = outcome;
            let _ = self.save(&s);
        }
    }

    /// Record an event: handed to the network in the background, within a
    /// few seconds, with no retry; dropped when too many are in flight or
    /// there is no client. Never blocks the caller. Does nothing unless the
    /// person said yes.
    pub(crate) fn record(self: &Arc<Self>, event: &Event) {
        let Some(b) = self.prepare(event) else {
            return;
        };
        if self.client.is_none() {
            return;
        }
        if self.in_flight.fetch_add(1, Ordering::SeqCst) >= PENDING_MAX {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        if matches!(event, Event::AppOpened) {
            self.app_opened_sent.store(true, Ordering::SeqCst);
        }
        self.note_tried(&b);
        let key = self.next_key.fetch_add(1, Ordering::SeqCst);
        let guard = InFlight {
            vitals: Arc::clone(self),
            key,
        };
        let me = Arc::clone(self);
        let mut handles = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let h = tauri::async_runtime::spawn(async move {
            let _guard = guard;
            let outcome = me.post(&b).await;
            me.note_outcome(&b, outcome);
        });
        handles.insert(key, h);
    }

    /// `app_opened` once per session. At launch, `at_start` records it when
    /// the person had already said yes; the first yes given later in this
    /// session records it here instead, so that first session still counts.
    /// The guard skips it when launch (or an earlier yes) already recorded it.
    fn record_app_opened_once(self: &Arc<Self>) {
        if self.app_opened_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        self.record(&Event::AppOpened);
    }

    async fn post(&self, b: &Value) -> Outcome {
        let Some(c) = &self.client else {
            return Outcome::NoAnswer;
        };
        let Ok(bytes) = serde_json::to_vec(b) else {
            return Outcome::NoAnswer;
        };
        match c
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => Outcome::Accepted,
            Ok(_) => Outcome::Refused,
            Err(_) => Outcome::NoAnswer,
        }
    }

    /// Events to send at the next start (an update restarts the app first).
    pub(crate) fn queue_for_next_start(&self, event: &Event) {
        if !event.valid() {
            return;
        }
        let mut s = self.lock();
        if s.enabled && s.pending.len() < PENDING_MAX {
            let (name, detail) = event.parts();
            let mut m = serde_json::Map::new();
            m.insert("event".into(), json!(name));
            if let Some((k, v)) = detail {
                m.insert(k.into(), v);
            }
            s.pending.push(PendingEvent(Value::Object(m)));
            let _ = self.save(&s);
        }
    }

    /// At start: what waited for it (an update, a crash marker), and the
    /// day-7 event once the person has been in for a week with sharing on.
    /// The queue is written empty first, so an offline start does not send
    /// the same update again at every later start.
    pub(crate) fn at_start(self: &Arc<Self>, sharing_on: bool) {
        let queued = {
            let mut s = self.lock();
            let q = std::mem::take(&mut s.pending);
            if !q.is_empty() {
                let _ = self.save(&s);
            }
            q
        };
        for p in queued {
            if let Ok(e) = serde_json::from_value::<Event>(p.0) {
                self.record(&e);
            }
        }
        if let Some(code) = take_crash(&self.dir) {
            self.record(&Event::Crash { code });
        }
        self.record(&Event::AppOpened);
        let due = {
            let s = self.lock();
            s.enabled
                && !s.day7_sent
                && sharing_on
                && s.opted_in_at.is_some_and(|t| now() >= t + 7 * DAY)
        };
        if due {
            let mut s = self.lock();
            s.day7_sent = true;
            let _ = self.save(&s);
            drop(s);
            self.record(&Event::SharingOnDay7);
        }
    }
}

/// Write a file only its owner can read (the id and the list are not secret,
/// but nothing else needs them).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// The marker the panic hook leaves, once (the code is `panic`).
fn take_crash(dir: &Path) -> Option<Code> {
    let p = dir.join(CRASH_FILE);
    let found = p.exists();
    let _ = std::fs::remove_file(&p);
    found.then(|| Code::new("panic")).flatten()
}

/// Leave the crash marker: called from the panic hook, no lock, no network.
pub(crate) fn leave_crash_marker(dir: &Path) {
    let _ = std::fs::write(dir.join(CRASH_FILE), b"1");
}

/// The vitals of a running app, if any.
fn of<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<Vitals>> {
    app.try_state::<Arc<Vitals>>().map(|s| Arc::clone(&s))
}

/// An update was installed: sent at the next start, when the app is back.
pub(crate) fn note_for_next_start<R: Runtime>(app: &AppHandle<R>, event: &Event) {
    if let Some(v) = of(app) {
        v.queue_for_next_start(event);
    }
}

/// What the window shows: `{asked, enabled, sent: [..]}`. Reads only.
#[tauri::command]
pub async fn vitals_status(state: State<'_, Arc<Vitals>>) -> Result<Value, IpcError> {
    Ok(state.status())
}

/// The person's yes or no, once or later in Settings. A yes needs the beta
/// terms accepted; a no never does.
#[tauri::command]
pub async fn vitals_set<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<Vitals>>,
    enabled: bool,
) -> Result<Value, IpcError> {
    if enabled {
        crate::terms::require(&app)?;
    }
    state
        .set_enabled(enabled)
        .map_err(|_| IpcError::new("vitals_not_saved"))?;
    if enabled {
        state.record_app_opened_once();
    }
    Ok(state.status())
}

/// "Reset my install id": a new random id; the list of what was sent goes.
#[tauri::command]
pub async fn vitals_reset_id(state: State<'_, Arc<Vitals>>) -> Result<Value, IpcError> {
    state
        .reset_id()
        .map_err(|_| IpcError::new("vitals_not_saved"))?;
    Ok(state.status())
}

/// A setup-flow event the window reports (screens 1 to 6, done, failed,
/// paired). Only those kinds are taken; a step outside 1 to 6 or a code that is
/// not a plain code is refused. It reaches the network, so it needs the
/// current beta terms: a yes given under older ones sends nothing (G14A3-1).
#[tauri::command]
pub async fn vitals_note<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<Vitals>>,
    event: SetupNote,
) -> Result<Value, IpcError> {
    crate::terms::require(&app)?;
    let e = event.into_event();
    if !e.valid() {
        return Err(IpcError::new("bad_request"));
    }
    state.record(&e);
    Ok(json!({}))
}

impl SetupNote {
    /// The event it stands for (a failure's code is mapped to G22a's list).
    fn into_event(self) -> Event {
        match self {
            Self::StepReached { step } => Event::SetupStepReached { step },
            Self::Completed => Event::SetupCompleted,
            Self::Failed { code } => Event::SetupFailed {
                code: Code::setup_failed(&code.0),
            },
            Self::PairCompleted => Event::PairCompleted,
        }
    }
}

/// What the window may report itself.
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupNote {
    #[serde(rename = "setup_step_reached")]
    StepReached { step: u8 },
    #[serde(rename = "setup_completed")]
    Completed,
    #[serde(rename = "setup_failed")]
    Failed { code: Code },
    /// The pairing finished (the window saw the other device's name).
    #[serde(rename = "pair_completed")]
    PairCompleted,
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    const ID: &str = "00112233445566778899aabbccddeeff";

    /// A fake collector: answers each request with `status`, and keeps
    /// the raw request (head and body).
    struct Fake {
        url: String,
        got: Arc<Mutex<Vec<String>>>,
    }

    fn fake(status: u16) -> Fake {
        fake_raw(format!(
            "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ))
    }

    /// Answers every request with `reply`; `""` hangs up without an answer
    /// after reading it (the 204 that is lost).
    fn fake_raw(reply: String) -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/vitals", l.local_addr().unwrap());
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        let g = got.clone();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len || n == 0 {
                            break;
                        }
                    } else if n == 0 {
                        break;
                    }
                }
                g.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).to_string());
                if reply.is_empty() {
                    std::thread::sleep(Duration::from_secs(4));
                } else {
                    let _ = s.write_all(reply.as_bytes());
                }
            }
        });
        Fake { url, got }
    }

    fn vitals_at(dir: &Path, url: &str) -> Arc<Vitals> {
        let mut v = Vitals::open(dir);
        v.url = url.to_owned();
        v.client = Some(
            reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
        );
        Arc::new(v)
    }

    /// Until `f` holds, polled every 20 ms, for at most [`WAIT`]. The sends
    /// run on background threads, and the slowest ends only at the client's
    /// 2 s limit; on a loaded Windows runner, with the desktop suite in
    /// parallel, 4 s was not enough (train 141, 15 Dec 2026). A held
    /// condition returns at once, so a fast run costs nothing. The deadline
    /// is monotonic: a wall-clock step on the runner doesn't move it.
    fn wait_for(f: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + WAIT;
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out after {WAIT:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// See [`wait_for`].
    const WAIT: Duration = Duration::from_secs(15);

    fn every_event() -> Vec<Event> {
        let c = |s: &str| Code::new(s).unwrap();
        vec![
            Event::AppOpened,
            Event::SetupStepReached { step: 3 },
            Event::SetupCompleted,
            Event::SetupFailed {
                code: c("relay_unreachable"),
            },
            Event::PairCompleted,
            Event::FirstTaskReceived,
            Event::SharingOnDay7,
            Event::UpdateInstalled,
            Event::Crash { code: c("panic") },
        ]
    }

    /// The contract with G22a: the five documented fields, and a step or a
    /// code on three events; nothing else, whatever the event.
    #[test]
    fn a_body_has_only_the_documented_fields() {
        let allowed = ["event", "install_id", "app_version", "os", "ts"];
        for e in every_event() {
            let b = body_with(&e, ID, "0.9.1", "macos", 1_800_000_000);
            let keys: Vec<&String> = b.as_object().unwrap().keys().collect();
            assert_eq!(keys.len(), 5, "{keys:?}");
            for k in keys {
                assert!(allowed.contains(&k.as_str()), "{k}");
            }
        }
        let names: Vec<String> = every_event().iter().map(Event::wire).collect();
        assert_eq!(
            names,
            [
                "app_opened",
                "setup_step_reached:3",
                "setup_completed",
                "setup_failed:relay_unreachable",
                "pair_completed",
                "first_task_received",
                "sharing_on_day_7",
                "update_installed",
                "crash:panic"
            ]
        );
    }

    /// Adding a free-text field to an event fails this: the enum may hold
    /// only a number, or a `Code`.
    #[test]
    fn no_event_can_carry_free_text() {
        let src = include_str!("vitals.rs");
        let def = src.split("pub(crate) enum Event {").nth(1).unwrap();
        let def = &def[..def.find("\n}\n").unwrap()];
        for field in def.lines().filter(|l| l.contains('{') || l.contains(':')) {
            for bad in ["String", "&str", "Path", "Value", "Vec", "Option"] {
                assert!(!field.contains(bad), "{field}");
            }
        }
        let note = src.split("pub enum SetupNote {").nth(1).unwrap();
        let note = &note[..note.find("\n}\n").unwrap()];
        for bad in ["String", "&str", "Path", "Value", "Vec"] {
            assert!(!note.contains(bad), "{bad}");
        }
        // A code is a plain machine code, never a sentence, path or name.
        for bad in [
            "",
            "Sam's laptop",
            "/Users/me",
            "a b",
            "UPPER",
            "é",
            &"a".repeat(41),
            "x-y",
            "../x",
        ] {
            assert!(Code::new(bad).is_none(), "{bad:?}");
        }
        assert!(Code::new("relay_unreachable").is_some());
        assert!(
            serde_json::from_value::<Event>(json!({"event": "setup_failed", "code": "/Users/me"}))
                .is_err()
        );
        // An extra field is never carried into a body.
        let e: Event = serde_json::from_value(json!({"event": "app_opened", "name": "x"})).unwrap();
        assert!(body_with(&e, ID, "0.9.1", "macos", 1).get("name").is_none());
        assert!(serde_json::from_value::<Event>(json!({"event": "task_text"})).is_err());
    }

    #[test]
    fn a_step_outside_one_to_six_is_refused() {
        assert!(!Event::SetupStepReached { step: 0 }.valid());
        assert!(!Event::SetupStepReached { step: 7 }.valid());
        assert!(Event::SetupStepReached { step: 6 }.valid());
        let d = tempfile::tempdir().unwrap();
        let v = vitals_at(d.path(), "http://127.0.0.1:9/x");
        v.set_enabled(true).unwrap();
        assert!(v.prepare(&Event::SetupStepReached { step: 9 }).is_none());
    }

    #[test]
    fn nothing_is_sent_until_the_person_says_yes() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        assert_eq!(v.status()["asked"], false);
        v.record(&Event::AppOpened);
        v.at_start(true);
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.got.lock().unwrap().is_empty());
        v.set_enabled(false).unwrap(); // a no: asked, still off
        assert_eq!(v.status()["asked"], true);
        v.record(&Event::AppOpened);
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.got.lock().unwrap().is_empty());
    }

    fn rows(v: &Vitals) -> Vec<(String, Value)> {
        v.status()["sent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["outcome"].as_str().unwrap().to_owned(), r["body"].clone()))
            .collect()
    }

    fn wait_outcome(v: &Vitals, outcome: &str) {
        wait_for(|| rows(v).first().is_some_and(|r| r.0 == outcome));
    }

    /// Contract test against a fake collector: the request, the body, the
    /// headers, and the list of what was sent.
    #[test]
    fn an_event_goes_as_documented_and_is_listed_as_sent() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.record(&Event::SetupFailed {
            code: Code::new("relay_unreachable").unwrap(),
        });
        wait_outcome(&v, "accepted");
        let raw = f.got.lock().unwrap()[0].clone();
        let (head, body_text) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /v1/vitals HTTP/1.1"), "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("content-type: application/json"));
        assert!(!lower.contains("cookie:") && !lower.contains("authorization:"));
        let sent: Value = serde_json::from_str(body_text).unwrap();
        assert_eq!(sent["event"], "setup_failed:relay_unreachable");
        assert!(sent.get("code").is_none() && sent.get("step").is_none());
        assert_eq!(sent["os"], os_family().unwrap());
        assert_eq!(sent["app_version"], env!("CARGO_PKG_VERSION"));
        // The time is the hour (the collector keeps the hour).
        assert!(
            sent["ts"].as_u64().unwrap() > 1_700_000_000
                && sent["ts"].as_u64().unwrap().is_multiple_of(3600)
        );
        // The list shows exactly what was sent.
        assert_eq!(rows(&v)[0].1, sent);
        // And it is kept on this computer.
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(d.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(on_disk["sent"][0]["body"], sent);
        assert_eq!(on_disk["sent"][0]["outcome"], "accepted");
    }

    #[test]
    fn the_install_id_is_random_and_goes_with_a_no_or_a_reset() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        let first = v.lock().install_id.clone().unwrap();
        // A version 4 UUID, in its usual form.
        // 32 lowercase hex characters, the form the collector takes.
        assert_eq!(first.len(), 32);
        assert!(
            first
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        v.record(&Event::AppOpened);
        wait_outcome(&v, "accepted");
        v.reset_id().unwrap();
        let second = v.lock().install_id.clone().unwrap();
        assert_ne!(first, second);
        assert_eq!(v.status()["sent"], json!([]));
        v.set_enabled(false).unwrap();
        assert!(v.lock().install_id.is_none());
        assert!(v.lock().opted_in_at.is_none());
        v.set_enabled(true).unwrap();
        assert_ne!(v.lock().install_id.clone().unwrap(), second);
    }

    #[test]
    fn only_the_last_hundred_sent_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let v = vitals_at(d.path(), "http://127.0.0.1:9/x");
        v.set_enabled(true).unwrap();
        let id = v.lock().install_id.clone().unwrap();
        for i in 0..130u64 {
            v.note_tried(&body_with(
                &Event::AppOpened,
                &id,
                "0.9.1",
                "macos",
                1_800_000_000 + i,
            ));
        }
        let list = rows(&v);
        assert_eq!(list.len(), SENT_KEEP);
        assert_eq!(list[0].1["ts"], 1_800_000_030u64);
    }

    /// An event on its way when the person says no is stopped, not listed,
    /// and cannot be listed later.
    #[test]
    fn an_event_on_its_way_when_the_person_says_no_is_stopped_and_not_listed() {
        let d = tempfile::tempdir().unwrap();
        let f = fake_raw(String::new()); // reads it, never answers
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.record(&Event::AppOpened);
        wait_for(|| !f.got.lock().unwrap().is_empty());
        assert_eq!(rows(&v)[0].0, "tried");
        v.set_enabled(false).unwrap();
        wait_for(|| v.in_flight.load(Ordering::SeqCst) == 0);
        assert_eq!(rows(&v).len(), 0);
        let b = body_with(&Event::AppOpened, ID, "0.9.1", "macos", 1);
        v.note_outcome(&b, Outcome::Accepted);
        assert_eq!(rows(&v).len(), 0);
    }

    /// B-1: every event handed to the network is listed with what came back:
    /// offline, a refusal (also a route that is off: 404), and a lost answer
    /// for a body that did arrive. None is retried.
    #[test]
    fn every_event_that_was_tried_is_listed_with_its_outcome() {
        let d = tempfile::tempdir().unwrap();
        // A port nothing listens on: no answer.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/vitals", l.local_addr().unwrap());
        drop(l);
        let v = vitals_at(d.path(), &url);
        v.set_enabled(true).unwrap();
        v.record(&Event::AppOpened);
        wait_for(|| v.in_flight.load(Ordering::SeqCst) == 0);
        assert_eq!(rows(&v)[0].0, "no_answer");
        for (status, want) in [
            (404u16, "refused"),
            (429, "refused"),
            (422, "refused"),
            (500, "refused"),
        ] {
            let dd = tempfile::tempdir().unwrap();
            let f = fake(status);
            let v = vitals_at(dd.path(), &f.url);
            v.set_enabled(true).unwrap();
            v.record(&Event::AppOpened);
            wait_outcome(&v, want);
            assert_eq!(f.got.lock().unwrap().len(), 1, "no retry");
        }
        // The body arrives and the answer never does (the 2 s client limit).
        let dd = tempfile::tempdir().unwrap();
        let f = fake_raw(String::new());
        let v = vitals_at(dd.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.record(&Event::AppOpened);
        wait_outcome(&v, "no_answer");
        assert_eq!(f.got.lock().unwrap().len(), 1);
        assert!(rows(&v)[0].1["install_id"].is_string());
    }

    /// A "tried" row left by an app that ended first is read back as "no answer".
    #[test]
    fn a_row_left_on_its_way_reads_back_as_no_answer() {
        let d = tempfile::tempdir().unwrap();
        let v = vitals_at(d.path(), "http://127.0.0.1:9/x");
        v.set_enabled(true).unwrap();
        let id = v.lock().install_id.clone().unwrap();
        v.note_tried(&body_with(
            &Event::AppOpened,
            &id,
            "0.9.1",
            "macos",
            1_800_000_000,
        ));
        let again = Vitals::open(d.path());
        assert_eq!(rows(&again)[0].0, "no_answer");
    }

    #[test]
    fn no_more_than_fifty_are_in_flight() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.in_flight.store(PENDING_MAX, Ordering::SeqCst);
        v.record(&Event::AppOpened);
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.got.lock().unwrap().is_empty());
        assert_eq!(v.in_flight.load(Ordering::SeqCst), PENDING_MAX);
    }

    #[test]
    fn day_seven_is_sent_once_and_only_with_sharing_on() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.at_start(true); // too early
        wait_for(|| f.got.lock().unwrap().len() == 1); // app_opened only
        v.lock().opted_in_at = Some(now() - 8 * DAY);
        v.at_start(false);
        wait_for(|| f.got.lock().unwrap().len() == 2);
        v.at_start(true);
        wait_for(|| f.got.lock().unwrap().len() == 4); // app_opened + day 7
        v.at_start(true);
        wait_for(|| f.got.lock().unwrap().len() == 5); // app_opened only
        let names: Vec<String> = f
            .got
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.split_once("\r\n\r\n").unwrap().1.to_owned())
            .map(|b| {
                serde_json::from_str::<Value>(&b).unwrap()["event"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            names.iter().filter(|n| *n == "sharing_on_day_7").count(),
            1,
            "{names:?}"
        );
    }

    #[test]
    fn an_update_and_a_crash_are_reported_at_the_next_start() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.queue_for_next_start(&Event::UpdateInstalled);
        leave_crash_marker(d.path());
        let again = vitals_at(d.path(), &f.url);
        again.at_start(false);
        wait_for(|| f.got.lock().unwrap().len() == 3);
        let all = f.got.lock().unwrap().join("\n");
        assert!(
            all.contains("update_installed")
                && all.contains("crash:panic")
                && all.contains("app_opened")
        );
        // The marker is gone: the next start does not report it again.
        assert!(take_crash(d.path()).is_none());
    }

    /// A yes needs the beta terms, called as the command is: without them it
    /// is refused and nothing changes; a no never needs them.
    #[test]
    fn saying_yes_needs_the_terms_and_saying_no_does_not() {
        let d = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        app.manage(Arc::new(Vitals::open(d.path())));
        let st = app.state::<Arc<Vitals>>();
        let err =
            tauri::async_runtime::block_on(vitals_set(app.handle().clone(), st.clone(), true));
        assert!(err.is_err(), "a yes without the terms");
        assert_eq!(st.status()["enabled"], false);
        assert_eq!(st.status()["asked"], false);
        let ok =
            tauri::async_runtime::block_on(vitals_set(app.handle().clone(), st.clone(), false));
        assert!(ok.is_ok());
        assert_eq!(st.status()["asked"], true);
    }

    /// G14A3-1: usage counts on from before, new terms not accepted: the
    /// window's report is refused and nothing leaves this computer.
    #[test]
    fn a_note_before_the_current_terms_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        let app = tauri::test::mock_app();
        app.manage(v);
        let st = app.state::<Arc<Vitals>>();
        let err = tauri::async_runtime::block_on(vitals_note(
            app.handle().clone(),
            st.clone(),
            SetupNote::Completed,
        ));
        assert_eq!(err.unwrap_err(), IpcError::new("terms_not_accepted"));
        // Not even queued: the list of what was sent stays empty.
        assert_eq!(st.status()["sent"], json!([]));
        assert!(f.got.lock().unwrap().is_empty());
        let saved: Value =
            serde_json::from_slice(&std::fs::read(d.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["pending"].as_array().map_or(0, Vec::len), 0);
        // With the current terms accepted the same call sends.
        let settings = tempfile::tempdir().unwrap();
        let bg = crate::background::Background::new(crate::settings::Store::open(settings.path()));
        crate::terms::accept(&bg.settings, crate::terms::VERSION).unwrap();
        app.manage(bg);
        tauri::async_runtime::block_on(vitals_note(
            app.handle().clone(),
            st.clone(),
            SetupNote::Completed,
        ))
        .unwrap();
        wait_for(|| !f.got.lock().unwrap().is_empty());
    }

    /// The window can report only setup events; a failure code outside G22a's
    /// list leaves the computer as `other`.
    #[test]
    fn the_window_can_report_only_setup_events_and_codes_come_from_the_list() {
        for bad in [
            json!({"event": "crash", "code": "panic"}),
            json!({"event": "first_task_received"}),
            json!({"event": "app_opened"}),
            json!({"event": "update_installed"}),
            json!({"event": "sharing_on_day_7"}),
            json!({"event": "setup_step_reached", "step": 1, "extra": 1}),
            json!({"event": "setup_failed", "code": "a b"}),
            json!({"event": "setup_failed"}),
        ] {
            assert!(
                serde_json::from_value::<SetupNote>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        let n: SetupNote =
            serde_json::from_value(json!({"event": "setup_failed", "code": "sams_macbook_pro"}))
                .unwrap();
        assert_eq!(n.into_event().wire(), "setup_failed:other");
        for c in SETUP_FAILED_CODES {
            let n: SetupNote =
                serde_json::from_value(json!({"event": "setup_failed", "code": c})).unwrap();
            assert_eq!(n.into_event().wire(), format!("setup_failed:{c}"));
        }
        // The app's own codes today are not in the list: they count as other.
        for c in [
            "not_built",
            "terms_not_accepted",
            "no_connector",
            "link_unavailable",
        ] {
            assert_eq!(Code::setup_failed(c).0, "other");
        }
        let step: SetupNote =
            serde_json::from_value(json!({"event": "setup_step_reached", "step": 9})).unwrap();
        assert!(!step.into_event().valid());
    }

    /// S-4, with the sender's own client: an `http://` address is refused,
    /// and a redirect is never followed (the second listener gets nothing).
    #[test]
    #[allow(clippy::many_single_char_names)]
    fn the_real_client_is_https_only_and_follows_no_redirect() {
        let c = vitals_client(true).unwrap();
        let f = fake(204);
        let r = tauri::async_runtime::block_on(c.post(&f.url).body("x").send());
        assert!(r.is_err(), "http refused");
        assert!(f.got.lock().unwrap().is_empty());
        for code in [301u16, 302, 307, 308] {
            let second = fake(204);
            let first = fake_raw(format!(
                "HTTP/1.1 {code} X\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                second.url
            ));
            let d = tempfile::tempdir().unwrap();
            let mut v = Vitals::open(d.path());
            v.url = first.url.clone();
            v.client = Some(vitals_client(false).unwrap());
            let v = Arc::new(v);
            v.set_enabled(true).unwrap();
            v.record(&Event::AppOpened);
            wait_outcome(&v, "refused");
            assert_eq!(first.got.lock().unwrap().len(), 1);
            std::thread::sleep(Duration::from_millis(100));
            assert!(second.got.lock().unwrap().is_empty(), "{code} was followed");
        }
        assert!(ENDPOINT.starts_with("https://relay.batonly.ai/"));
    }

    /// B-2: a no or a reset that cannot be written down is not shown as done,
    /// and nothing is sent until it can be.
    #[cfg(unix)]
    #[test]
    fn a_no_that_cannot_be_written_keeps_sending_off_and_says_so() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        let lock = |mode| {
            std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        };
        lock(0o500);
        if std::fs::write(d.path().join("probe"), b"x").is_ok() {
            lock(0o700);
            return; // the data folder stays writable here (running as root)
        }
        // A reset that cannot be saved: an error, sending off, the old id gone from memory.
        assert!(v.reset_id().is_err());
        assert_eq!(v.status()["enabled"], false);
        v.record(&Event::AppOpened);
        // A no that cannot be saved or removed: an error, still off.
        assert!(v.set_enabled(false).is_err());
        assert_eq!(v.status()["enabled"], false);
        v.record(&Event::AppOpened);
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.got.lock().unwrap().is_empty(), "nothing is sent");
        // A yes that cannot be saved changes nothing.
        assert!(v.set_enabled(true).is_err());
        assert_eq!(v.status()["enabled"], false);
        // Fixed: a yes works again and sending resumes.
        lock(0o700);
        v.set_enabled(true).unwrap();
        v.record(&Event::AppOpened);
        wait_for(|| f.got.lock().unwrap().len() == 1);
    }

    /// An unsaved no whose old file cannot be removed would come back as a
    /// yes at the next start; with a writable folder it is removed.
    #[test]
    fn a_no_leaves_nothing_that_says_yes_on_disk() {
        let d = tempfile::tempdir().unwrap();
        let v = vitals_at(d.path(), "http://127.0.0.1:9/x");
        v.set_enabled(true).unwrap();
        v.queue_for_next_start(&Event::UpdateInstalled);
        v.set_enabled(false).unwrap();
        let again = Vitals::open(d.path());
        let s = again.lock();
        assert!(
            s.asked
                && !s.enabled
                && s.install_id.is_none()
                && s.pending.is_empty()
                && s.sent.is_empty()
        );
    }

    /// Upgrade from 0.9.0 (no file), a damaged file, an older shape, another
    /// question's yes, and a hand-edited id all read as "not asked, off".
    #[test]
    fn a_missing_damaged_or_odd_file_reads_as_off() {
        let on = |extra: Value| {
            let mut m = json!({"asked": true, "enabled": true, "consent": CONSENT_VERSION,
                "install_id": ID, "opted_in_at": 1, "day7_sent": false, "pending": [], "sent": []});
            for (k, v) in extra.as_object().unwrap() {
                m[k] = v.clone();
            }
            m
        };
        let case = |bytes: Option<Vec<u8>>| {
            let d = tempfile::tempdir().unwrap();
            if let Some(b) = bytes {
                std::fs::write(d.path().join(FILE), b).unwrap();
            }
            let v = Vitals::open(d.path());
            let s = v.lock();
            (s.asked, s.enabled)
        };
        assert_eq!(case(None), (false, false));
        assert_eq!(case(Some(b"{not json".to_vec())), (false, false));
        assert_eq!(
            case(Some(br#"{"enabled": true, "install_id": "x"}"#.to_vec())),
            (false, false)
        );
        assert_eq!(
            case(Some(
                serde_json::to_vec(&on(json!({"consent": 0}))).unwrap()
            )),
            (false, false)
        );
        assert_eq!(
            case(Some(
                serde_json::to_vec(&on(json!({"install_id": "not-an-id"}))).unwrap()
            )),
            (false, false)
        );
        assert_eq!(
            case(Some(
                serde_json::to_vec(&on(json!({"install_id": ID.to_uppercase()}))).unwrap()
            )),
            (false, false)
        );
        assert_eq!(
            case(Some(serde_json::to_vec(&on(json!({}))).unwrap())),
            (true, true)
        );
        // A huge list is cut to the last hundred on load.
        let d = tempfile::tempdir().unwrap();
        let rows: Vec<Value> = (0..500)
            .map(|i| json!({"body": body_with(&Event::AppOpened, ID, "0.9.1", "macos", 1_800_000_000 + i), "outcome": "accepted"}))
            .collect();
        std::fs::write(
            d.path().join(FILE),
            serde_json::to_vec(&on(json!({"sent": rows}))).unwrap(),
        )
        .unwrap();
        assert_eq!(Vitals::open(d.path()).lock().sent.len(), SENT_KEEP);
    }

    /// Upgrade with no file and an update installed: nothing is queued and
    /// nothing is sent, and the crash marker is cleared without a report.
    #[test]
    fn a_start_with_no_answer_yet_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.queue_for_next_start(&Event::UpdateInstalled);
        leave_crash_marker(d.path());
        v.at_start(true);
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.got.lock().unwrap().is_empty());
        assert!(v.lock().pending.is_empty());
    }

    /// The queue is written empty at the start that takes it, so an offline
    /// start does not send the same update at every later start.
    #[test]
    fn a_queued_event_is_taken_once() {
        let d = tempfile::tempdir().unwrap();
        let f = fake(204);
        let v = vitals_at(d.path(), &f.url);
        v.set_enabled(true).unwrap();
        v.queue_for_next_start(&Event::UpdateInstalled);
        let again = vitals_at(d.path(), &f.url);
        again.at_start(false);
        wait_for(|| f.got.lock().unwrap().len() == 2);
        let third = Vitals::open(d.path());
        assert!(third.lock().pending.is_empty());
    }

    /// The contract with the collector (G22a): `docs/protocol/examples/
    /// vitals.vector.json` is the one file; the relay's tests check the relay
    /// against it and this checks what the app sends against it.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn what_the_app_sends_is_what_the_vector_accepts() {
        let v: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/vitals.vector.json"
        ))
        .unwrap();
        let strs = |x: &Value| -> Vec<String> {
            x.as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect()
        };
        let mut mine: Vec<Event> = vec![];
        for name in strs(&v["plain_events"]) {
            let e: Event = serde_json::from_value(json!({"event": name})).unwrap();
            assert_eq!(e.wire(), name, "a plain event the vector lists");
            mine.push(e);
        }
        for step in v["step_event"]["steps"].as_array().unwrap() {
            let step = u8::try_from(step.as_u64().unwrap()).unwrap();
            let e = Event::SetupStepReached { step };
            assert!(e.valid());
            assert_eq!(e.wire(), format!("setup_step_reached:{step}"));
            mine.push(e);
        }
        for code in strs(&v["code_events"]["setup_failed"]) {
            let e = Event::SetupFailed {
                code: Code::new(&code).expect("a listed code is a plain code"),
            };
            assert_eq!(e.wire(), format!("setup_failed:{code}"));
            mine.push(e);
        }
        for code in strs(&v["code_events"]["crash"]) {
            let e = Event::Crash {
                code: Code::new(&code).unwrap(),
            };
            assert_eq!(e.wire(), format!("crash:{code}"));
            mine.push(e);
        }
        // Every kind of event the enum has is one the vector lists.
        let listed: Vec<String> = strs(&v["plain_events"]);
        for e in every_event() {
            let w = e.wire();
            let name = w.split(':').next().unwrap();
            assert!(
                listed.iter().any(|p| p == name)
                    || name == v["step_event"]["name"].as_str().unwrap()
                    || v["code_events"].get(name).is_some(),
                "the vector does not list {name}"
            );
        }
        // Nothing the vector refuses is ever built, and every body has exactly its fields.
        let refused = strs(&v["refused_events"]);
        let fields = strs(&v["body_fields"]);
        let os_ok = strs(&v["os"]["accepted"]);
        for e in &mine {
            assert!(!refused.contains(&e.wire()), "{}", e.wire());
            let b = body_with(
                e,
                &new_install_id().unwrap(),
                env!("CARGO_PKG_VERSION"),
                "macos",
                1_800_000_000,
            );
            let mut keys: Vec<String> = b.as_object().unwrap().keys().cloned().collect();
            let mut want = fields.clone();
            keys.sort();
            want.sort();
            assert_eq!(keys, want);
            assert!(os_ok.contains(&b["os"].as_str().unwrap().to_owned()));
        }
        // What the vector refuses as a code, `Code` refuses too.
        for bad in [
            "setup_failed:",
            "setup_failed:Has Space",
            "setup_failed:a.b",
            "crash:../etc",
        ] {
            assert!(refused.contains(&bad.to_owned()));
            assert!(Code::new(bad.split_once(':').unwrap().1).is_none(), "{bad}");
        }
        // The id is 32 lowercase hex; none of the id forms it refuses is one we make.
        let id = new_install_id().unwrap();
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        assert!(!strs(&v["install_id"]["refused"]).contains(&id));
        // The version is MAJOR.MINOR.PATCH, optionally -beta.N or -rc.N (N digits).
        let ver = env!("CARGO_PKG_VERSION");
        let (core, pre) = ver
            .split_once('-')
            .map_or((ver, None), |(a, b)| (a, Some(b)));
        let digits = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
        assert!(
            core.split('.').count() == 3 && core.split('.').all(digits),
            "{ver}"
        );
        if let Some(p) = pre {
            let (word, n) = p.split_once('.').unwrap_or((p, ""));
            assert!(matches!(word, "beta" | "rc") && digits(n), "{ver}");
        }
        // Whole bodies: what the app builds for the vector's inputs is exactly
        // the vector's accepted bodies, and never one it refuses. The relay's
        // tests feed the same entries to its real validator.
        let inp = &v["body_inputs"];
        let (id, ver_in, os_in, ts_in) = (
            inp["install_id"].as_str().unwrap(),
            inp["app_version"].as_str().unwrap(),
            inp["os"].as_str().unwrap(),
            inp["ts"].as_u64().unwrap(),
        );
        let accepted = v["accepted_bodies"].as_array().unwrap();
        assert_ne!(accepted.len(), 0);
        for want in accepted {
            let e =
                Event::from_wire(want["event"].as_str().unwrap()).expect("an event the app has");
            assert_eq!(&body_with(&e, id, ver_in, os_in, ts_in), want);
        }
        let refused_bodies = v["refused_bodies"].as_array().unwrap();
        assert_ne!(refused_bodies.len(), 0);
        for e in every_event().iter().chain(&mine) {
            let b = body_with(e, id, ver_in, os_in, ts_in);
            assert!(!refused_bodies.contains(&b), "{b}");
        }
        // The operating systems this app reports are ones the vector accepts.
        assert!(os_family().is_none_or(|o| os_ok.contains(&o.to_owned())));
    }

    /// #1230: the app's list of setup failures is the shared file's, both
    /// ways, so a code added to one is not quietly sent as `other`.
    #[test]
    fn the_setup_failure_codes_are_the_vectors() {
        let v: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/vitals.vector.json"
        ))
        .unwrap();
        let mut listed: Vec<&str> = v["code_events"]["setup_failed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap())
            .collect();
        let mut mine = SETUP_FAILED_CODES.to_vec();
        listed.sort_unstable();
        mine.sort_unstable();
        assert_eq!(mine, listed);
    }

    /// Item 2532 (fix 2): `app_opened` is recorded at launch when the person
    /// had already said yes. A first yes given later in the same session must
    /// send it too — once — so that first session still counts.
    mod first_session_accept_sends_app_opened {
        use super::{Fake, fake, rows, vitals_at, wait_for};
        use crate::vitals::{Vitals, vitals_set};
        use serde_json::Value;
        use std::sync::Arc;
        use std::time::Duration;
        use tauri::Manager;

        /// A mock app whose beta terms are accepted and which holds `v`.
        /// The terms gate a yes; a no never needs them. The settings folder
        /// is returned too so it lives as long as the app needs it.
        fn accepted_app(
            v: Arc<Vitals>,
        ) -> (tauri::App<tauri::test::MockRuntime>, tempfile::TempDir) {
            let app = tauri::test::mock_app();
            let settings = tempfile::tempdir().unwrap();
            let bg =
                crate::background::Background::new(crate::settings::Store::open(settings.path()));
            crate::terms::accept(&bg.settings, crate::terms::VERSION).unwrap();
            app.manage(bg);
            app.manage(v);
            (app, settings)
        }

        fn events(f: &Fake) -> Vec<String> {
            f.got
                .lock()
                .unwrap()
                .iter()
                .map(|r| {
                    serde_json::from_str::<Value>(r.split_once("\r\n\r\n").unwrap().1)
                        .unwrap()["event"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect()
        }

        #[test]
        fn the_first_yes_sends_app_opened_exactly_once() {
            let d = tempfile::tempdir().unwrap();
            let f = fake(204);
            let v = vitals_at(d.path(), &f.url);
            // First launch: no yes yet, so nothing leaves.
            v.at_start(false);
            std::thread::sleep(Duration::from_millis(300));
            assert!(f.got.lock().unwrap().is_empty());
            // The person accepts usage counts in this same session.
            let (app, _settings) = accepted_app(v.clone());
            let st = app.state::<Arc<Vitals>>();
            tauri::async_runtime::block_on(vitals_set(app.handle().clone(), st.clone(), true))
                .unwrap();
            wait_for(|| f.got.lock().unwrap().len() == 1);
            assert_eq!(events(&f), ["app_opened"]);
            assert_eq!(rows(&v).len(), 1);
            // Once only: the same yes again in the session adds nothing.
            tauri::async_runtime::block_on(vitals_set(app.handle().clone(), st.clone(), true))
                .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(f.got.lock().unwrap().len(), 1);
            assert_eq!(rows(&v).len(), 1);
        }

        #[test]
        fn a_yes_after_a_launch_that_recorded_it_adds_nothing() {
            let d = tempfile::tempdir().unwrap();
            let f = fake(204);
            let v = vitals_at(d.path(), &f.url);
            v.set_enabled(true).unwrap(); // said yes in an earlier session
            let (app, _settings) = accepted_app(v.clone());
            let st = app.state::<Arc<Vitals>>();
            v.at_start(false); // this launch records app_opened
            wait_for(|| f.got.lock().unwrap().len() == 1);
            assert_eq!(events(&f), ["app_opened"]);
            // A same-session accept (the command) must not send a second one.
            tauri::async_runtime::block_on(vitals_set(app.handle().clone(), st.clone(), true))
                .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(f.got.lock().unwrap().len(), 1);
            assert_eq!(rows(&v).len(), 1);
        }
    }
}
