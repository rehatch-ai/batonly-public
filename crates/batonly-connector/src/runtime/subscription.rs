//! `subscription_login_warning` (#525): can the shared agent's model use
//! B's personal subscription?
//!
//! Owner decision 2026-11-20 (legal D2, option b): **warn, don't refuse.**
//! When a model login the shared agent's turns can use is a personal plan
//! (`ChatGPT` or Codex OAuth, a Claude Pro or Max login, Nous Portal, ...),
//! "sharer pays" (Mode 1) and starter tasks are still allowed, and B is
//! told that the plan's terms may bar serving other people. The warning is
//! B's alone: it never goes into A-facing task metadata, Agent Cards or
//! grants. Claude Code's refusal (#52) is separate and unchanged.
//!
//! The scope is every login the **shared agent's turns** can use, nothing
//! else. "Can use", not "uses": the runtimes rotate through credentials
//! (cooldowns, failover to the next profile, to the next fallback model,
//! to an environment variable), so a subscription anywhere in that chain
//! warns.
//! - OpenClaw: the shared agent's primary model and every fallback
//!   ([`detect_openclaw`]), each through the runtime it runs on and every
//!   eligible auth profile, config key and environment variable OpenClaw
//!   can pick for it from the shared agent's own auth store (B's other
//!   agents on the same gateway don't matter). In Mode 2 the entry's model
//!   is the loopback proxy, which is never a subscription.
//! - Hermes: the connector's shared home (`batonly-shared/hermes/<id>`):
//!   its `config.yaml` `model.provider` and every fallback entry
//!   (`fallback_providers`, `fallback_model`), `.env` and `auth.json`.
//!
//! What it reads, and what it keeps: only structure. Provider IDs, the
//! `type` / `mode` / `auth_type` / `source` fields, whether a secret field
//! is set, and which variable names are set. No credential value is
//! printed or kept beyond parsing; transient buffers (a parser's, the
//! raw text of a config read whole) may hold them briefly:
//! - SQLite stores are queried with `json_each` / `json_extract` for those
//!   fields alone (and a yes or no for each secret field), so no
//!   credential blob is ever loaded into this process.
//! - JSON files (`auth.json`, `auth-profiles.json`) are parsed as a stream
//!   into types whose secret fields are [`Secret`] (set or not, never the
//!   text); other members are skipped without being stored.
//! - `.env` files are streamed line by line and reduced to the names set
//!   (names shaped like variable names only); each line is zeroed once
//!   read.
//! - `openclaw.json` (JSON5) has no streaming parser here: it is read
//!   whole (at most 8 MiB) and parsed into typed views that keep only what
//!   the check needs (`agents` and `auth` as their model, roster and
//!   profile fields, secret fields as [`Secret`], `env` values as set or
//!   not), and the text is zeroed at once.
//! - Hermes's `config.yaml` (YAML) is read whole the same way, parsed,
//!   reduced to `model.provider` and the fallback entries' provider and
//!   whether each has its own key, and the text and the parsed tree are
//!   zeroed at once.
//!
//! Nothing read is ever printed except provider IDs, field and variable
//! names, file paths (quoted, on one line, control characters escaped:
//! [`batonly_core::log::untrusted`]), and model refs and `source` values
//! restricted to `[A-Za-z0-9._/:-]` ([`safe`]). Never an auth profile
//! ID: those often hold an email address.
//!
//! What could not be checked is said, never passed over: a file that is
//! missing or doesn't parse, a busy database, a runtime whose own login
//! this connector can't read, is a [`Detection::not_checked`] reason
//! (`connector doctor` shows `SKIP`), and what is never visible (the
//! OpenClaw gateway's own process environment) is a [`Detection::limits`]
//! line.
//!
//! Provider values ([`SubscriptionProvider::as_str`], stable `snake_case`):
//! `openai_codex`, `anthropic_claude`, `nous_portal`, `github_copilot`,
//! `google_gemini`, `qwen_portal`, `minimax_portal`, `xai_grok`,
//! `other_oauth` (an OAuth or token login for a provider not named here,
//! such as OpenClaw's Chutes OAuth or `CHUTES_OAUTH_TOKEN`: it signs in
//! to B's Chutes account, which OpenClaw's docs describe as OAuth or API
//! key access, not a personal plan, so it has no value of its own).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use zeroize::Zeroize;

/// The warning code ([`docs/protocol/errors.md`], "Connector warnings").
pub const SUBSCRIPTION_LOGIN_WARNING: &str = "subscription_login_warning";

/// What `connector doctor` says to do about it.
pub const SUBSCRIPTION_LOGIN_FIX: &str =
    "use an API key for that model, or choose to share with your subscription";

/// A personal-subscription login the shared agent's turns can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum SubscriptionProvider {
    /// `ChatGPT` / `OpenAI` Codex OAuth (OpenClaw `openai` with an `oauth`
    /// profile, Hermes `openai-codex`).
    OpenaiCodex,
    /// A Claude Pro or Max login: OAuth, a `claude setup-token` token, or
    /// Claude Code's credentials (OpenClaw `anthropic` with an `oauth` or
    /// `token` profile or `ANTHROPIC_OAUTH_TOKEN`, the `claude-cli`
    /// runtime; Hermes `anthropic` without an API key).
    AnthropicClaude,
    /// Nous Portal (Hermes `nous`, signed in; not the anonymous tier).
    NousPortal,
    /// GitHub Copilot (OpenClaw `github-copilot`, Hermes `copilot`).
    GithubCopilot,
    /// A Google Gemini or Antigravity OAuth login (OpenClaw
    /// `google-gemini-cli`, `google-antigravity`; Hermes `solstice`).
    GoogleGemini,
    /// Qwen OAuth (OpenClaw `qwen-portal`, Hermes `qwen-oauth`).
    QwenPortal,
    /// `MiniMax` OAuth (OpenClaw `minimax-portal`, Hermes `minimax-oauth`).
    MinimaxPortal,
    /// xAI Grok OAuth, `SuperGrok` or Premium+ (Hermes `xai-oauth`).
    XaiGrok,
    /// An OAuth or token login for a provider not named above.
    OtherOauth,
}

impl SubscriptionProvider {
    /// The stable `provider` parameter value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiCodex => "openai_codex",
            Self::AnthropicClaude => "anthropic_claude",
            Self::NousPortal => "nous_portal",
            Self::GithubCopilot => "github_copilot",
            Self::GoogleGemini => "google_gemini",
            Self::QwenPortal => "qwen_portal",
            Self::MinimaxPortal => "minimax_portal",
            Self::XaiGrok => "xai_grok",
            Self::OtherOauth => "other_oauth",
        }
    }

    /// Every value, for docs and tests.
    pub const ALL: [Self; 9] = [
        Self::OpenaiCodex,
        Self::AnthropicClaude,
        Self::NousPortal,
        Self::GithubCopilot,
        Self::GoogleGemini,
        Self::QwenPortal,
        Self::MinimaxPortal,
        Self::XaiGrok,
        Self::OtherOauth,
    ];

    /// What B reads for it.
    fn label(self) -> &'static str {
        match self {
            Self::OpenaiCodex => "a ChatGPT/Codex login",
            Self::AnthropicClaude => "a Claude subscription login",
            Self::NousPortal => "a Nous Portal login",
            Self::GithubCopilot => "a GitHub Copilot login",
            Self::GoogleGemini => "a Google Gemini login",
            Self::QwenPortal => "a Qwen OAuth login",
            Self::MinimaxPortal => "a MiniMax OAuth login",
            Self::XaiGrok => "an xAI Grok login",
            Self::OtherOauth => "an OAuth login",
        }
    }
}

impl fmt::Display for SubscriptionProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One subscription login found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionLogin {
    /// Which.
    pub provider: SubscriptionProvider,
    /// The runtime's own provider ID it was found under (`openai`).
    pub runtime_provider: String,
    /// Where: the model, the file and field, never a value or a profile ID.
    pub evidence: String,
}

impl SubscriptionLogin {
    /// What B reads: one line for B's log and `connector doctor`.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "the shared agent's model ({}) can use {} ({}), so \"sharer pays\" and starter tasks may run on your personal subscription, which is meant for your own use; sharing on it is your choice; they are still allowed",
            self.runtime_provider,
            self.provider.label(),
            self.evidence
        )
    }

    /// The line `batonly-connector` logs.
    #[must_use]
    pub fn log_line(&self) -> String {
        format!(
            "batonly-connector: warning: {SUBSCRIPTION_LOGIN_WARNING} {{provider={}}}: {}",
            self.provider,
            self.message()
        )
    }
}

/// What a detector found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detection {
    /// Subscription logins the shared agent's turns can use (one per
    /// provider; usually none or one).
    pub logins: Vec<SubscriptionLogin>,
    /// What could not be checked, and why (a missing or malformed file, a
    /// busy database, a runtime whose own login can't be read). No warning
    /// comes from it, and it is not a pass: `connector doctor` says `SKIP`.
    pub not_checked: Vec<String>,
    /// What this check can never see (the OpenClaw gateway's own process
    /// environment): said as "not checked" next to a pass.
    pub limits: Vec<String>,
}

impl Detection {
    /// Nothing checked, because of `why`.
    #[must_use]
    pub fn not_checked(why: impl Into<String>) -> Self {
        Self {
            not_checked: vec![why.into()],
            ..Self::default()
        }
    }

    fn push(&mut self, provider: SubscriptionProvider, runtime: &str, evidence: String) {
        if !self.logins.iter().any(|l| l.provider == provider) {
            self.logins.push(SubscriptionLogin {
                provider,
                runtime_provider: safe(runtime),
                evidence,
            });
        }
    }

    fn skip(&mut self, why: impl Into<String>) {
        let why = why.into();
        if !self.not_checked.contains(&why) {
            self.not_checked.push(why);
        }
    }

    fn skip_file(&mut self, path: &Path, why: impl fmt::Display) {
        self.skip(format!("{} could not be read ({why})", shown_path(path)));
    }

    fn limit(&mut self, what: impl Into<String>) {
        let what = what.into();
        if !self.limits.contains(&what) {
            self.limits.push(what);
        }
    }

    /// The provider values found, in order.
    #[must_use]
    pub fn providers(&self) -> Vec<SubscriptionProvider> {
        self.logins.iter().map(|l| l.provider).collect()
    }
}

/// What the connector logs for `d`: one `warning:` line per login, then
/// one "not checked" line per reason and limit.
#[must_use]
pub fn log_lines(d: &Detection) -> Vec<String> {
    d.logins
        .iter()
        .map(SubscriptionLogin::log_line)
        .chain(
            d.not_checked
                .iter()
                .chain(&d.limits)
                .map(|n| format!("batonly-connector: subscription check: not checked: {n}")),
        )
        .collect()
}

/// Dee's words (C44, Sam's choice B; updated 31 Dec 2026), printed once when a
/// share starts on a personal-subscription login: the command line's line.
pub const SHARE_ON_SUBSCRIPTION: &str =
    "A personal subscription is meant for your own use. Sharing on one is your choice.";

/// [`SHARE_ON_SUBSCRIPTION`] when the start's check found a login, else
/// `None` (nothing found, or only "not checked" reasons).
#[must_use]
pub fn share_note(d: &Detection) -> Option<&'static str> {
    (!d.logins.is_empty()).then_some(SHARE_ON_SUBSCRIPTION)
}

/// [`share_note`]'s tests, in their own file.
#[cfg(test)]
mod share_note_tests;

/// What changed from `before` to `now`, for the running connector's
/// re-check (#525): a `warning:` line per login now found; for a login no
/// longer found, a line per login that could not be re-checked (with the
/// reasons) when `now` has "not checked" reasons, since an unread file can
/// hide it; otherwise a line per login gone, or one line saying the
/// warning cleared when none is left (whatever limit lines stay, such as
/// the gateway environment's); and a line per "not checked" reason or
/// limit that came or went. Empty when nothing B needs to hear changed.
#[must_use]
pub fn change_lines(before: &Detection, now: &Detection) -> Vec<String> {
    const P: &str = "batonly-connector: subscription check:";
    let had = before.providers();
    let has = now.providers();
    let mut out: Vec<String> = now
        .logins
        .iter()
        .filter(|l| !had.contains(&l.provider))
        .map(SubscriptionLogin::log_line)
        .collect();
    let gone: Vec<&SubscriptionLogin> = before
        .logins
        .iter()
        .filter(|l| !has.contains(&l.provider))
        .collect();
    if !now.not_checked.is_empty() {
        let why = now.not_checked.join("; ");
        for l in gone {
            out.push(format!(
                "{P} {SUBSCRIPTION_LOGIN_WARNING} {{provider={}}} could not be re-checked ({why}): the shared agent's model may still use {}",
                l.provider,
                l.provider.label()
            ));
        }
    } else if !gone.is_empty() && now.logins.is_empty() {
        let which: Vec<&str> = gone.iter().map(|l| l.provider.as_str()).collect();
        out.push(format!(
            "{P} {SUBSCRIPTION_LOGIN_WARNING} cleared: the shared agent's model can no longer use the personal subscription login it could use before ({})",
            which.join(", ")
        ));
    } else {
        for l in gone {
            out.push(format!(
                "{P} {SUBSCRIPTION_LOGIN_WARNING} {{provider={}}} cleared: the shared agent's model can no longer use {}",
                l.provider,
                l.provider.label()
            ));
        }
    }
    let was = |n: &String| before.not_checked.contains(n) || before.limits.contains(n);
    let is = |n: &String| now.not_checked.contains(n) || now.limits.contains(n);
    for n in now.not_checked.iter().chain(&now.limits) {
        if !was(n) {
            out.push(format!("{P} not checked: {n}"));
        }
    }
    for n in &before.not_checked {
        if !is(n) {
            out.push(format!("{P} checked now (was not checked: {n})"));
        }
    }
    for n in &before.limits {
        if !is(n) {
            out.push(format!("{P} no longer applies (was not checked: {n})"));
        }
    }
    out
}

/// A file path for B's log and `connector doctor`: quoted, on one line
/// and free of control characters ([`batonly_core::log::untrusted`]),
/// since a path can come from B's config (an `agentDir`). Identifiers
/// keep the stricter [`safe`].
fn shown_path(p: &Path) -> String {
    batonly_core::log::untrusted(&p.display().to_string())
}

/// `s` with anything outside `[A-Za-z0-9._/:-]` as `?`, at most 120
/// characters: for model refs and `source` values read from B's files
/// (untrusted text) before they are printed.
#[must_use]
pub fn safe(s: &str) -> String {
    let mut out: String = s
        .chars()
        .take(120)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | ':' | '-') {
                c
            } else {
                '?'
            }
        })
        .collect();
    if s.chars().count() > 120 {
        out.push_str("...");
    }
    out
}

// ------------------------------------------------------------------ files

/// No runtime writes a config or store this big.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// A reader that fails once more than `left` bytes come, so the size limit
/// holds while reading (a file can grow after its metadata was read).
struct Limited<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut one = [0_u8; 1];
            return match self.inner.read(&mut one)? {
                0 => Ok(0),
                _ => Err(std::io::Error::other("larger than 8 MiB")),
            };
        }
        let n = usize::try_from(self.left)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let got = self.inner.read(&mut buf[..n])?;
        self.left = self
            .left
            .saturating_sub(u64::try_from(got).unwrap_or(u64::MAX));
        Ok(got)
    }
}

type SmallFile = std::io::BufReader<Limited<std::fs::File>>;

/// Open a file that may be missing: `None` when it is (nothing said), or
/// when it can't be opened (said as not checked).
fn open_small(path: &Path, d: &mut Detection) -> Option<SmallFile> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            d.skip_file(path, e);
            return None;
        }
        Ok(m) if !m.is_file() => {
            d.skip_file(path, "not a file");
            return None;
        }
        Ok(_) => {}
    }
    match std::fs::File::open(path) {
        Ok(f) => Some(std::io::BufReader::new(Limited {
            inner: f,
            left: MAX_FILE,
        })),
        Err(e) => {
            d.skip_file(path, e);
            None
        }
    }
}

/// A whole small file, for a parser that has no reader (JSON5, YAML). The
/// caller zeroes it once parsed.
fn read_small(path: &Path, d: &mut Detection) -> Option<String> {
    let mut r = open_small(path, d)?;
    let mut s = String::new();
    match r.read_to_string(&mut s) {
        Ok(_) => Some(s),
        Err(e) => {
            s.zeroize();
            d.skip_file(path, e);
            None
        }
    }
}

/// A JSON file parsed as a stream into `T`. `None` when missing or
/// unreadable (said as not checked).
fn read_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    what: &str,
    d: &mut Detection,
) -> Option<T> {
    let r = open_small(path, d)?;
    match serde_json::from_reader(r) {
        Ok(t) => Some(t),
        Err(e) if e.is_io() => {
            d.skip_file(path, e);
            None
        }
        Err(_) => {
            d.skip_file(path, format!("not the JSON {what} writes"));
            None
        }
    }
}

/// A variable name: `[A-Za-z_][A-Za-z0-9_]*`. Anything else on the left
/// of a `=` (a line that is not an assignment, a pasted secret) is never
/// kept.
fn is_env_name(name: &str) -> bool {
    let mut b = name.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The variable names a dotenv file sets to a non-empty value, and the
/// values of the names in `keep` (settings such as a provider ID, never
/// keys). Read line by line; other values are looked at only to see
/// whether they are empty, only names shaped like variable names are
/// kept ([`is_env_name`]), and each line is zeroed once read.
fn dotenv_scan(
    path: &Path,
    keep: &[&str],
    d: &mut Detection,
) -> Option<(BTreeSet<String>, BTreeMap<String, String>)> {
    let mut r = open_small(path, d)?;
    let mut names = BTreeSet::new();
    let mut kept = BTreeMap::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                line.zeroize();
                d.skip_file(path, e);
                return None;
            }
        }
        if let Ok(text) = std::str::from_utf8(&line) {
            let text = text.trim_start();
            let text = text.strip_prefix("export ").unwrap_or(text);
            if !text.starts_with('#')
                && let Some((name, value)) = text.split_once('=')
            {
                let name = name.trim();
                let value = value.trim().trim_matches(['"', '\'']);
                if is_env_name(name) && !value.is_empty() && !value.starts_with('#') {
                    if keep.contains(&name) {
                        kept.insert(name.to_owned(), value.to_owned());
                    }
                    names.insert(name.to_owned());
                }
            }
        }
        line.zeroize();
    }
    Some((names, kept))
}

// ------------------------------------------------------ secrets, unread

/// A secret field, reduced while parsing to whether it holds something:
/// the text itself is dropped by the deserializer, never stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Secret {
    /// Missing, `null`, empty or not a string or object.
    #[default]
    Absent,
    /// A non-empty string.
    Literal,
    /// An object (a `SecretRef` such as `{source: "env", id: ...}`).
    Ref,
}

impl Secret {
    fn literal(self) -> bool {
        self == Self::Literal
    }

    fn any(self) -> bool {
        self != Self::Absent
    }
}

struct SecretVisitor;

impl<'de> Visitor<'de> for SecretVisitor {
    type Value = Secret;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Secret, E> {
        Ok(if v.trim().is_empty() {
            Secret::Absent
        } else {
            Secret::Literal
        })
    }

    fn visit_string<E: de::Error>(self, mut v: String) -> Result<Secret, E> {
        let s = self.visit_str(&v);
        v.zeroize();
        s
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_none<E: de::Error>(self) -> Result<Secret, E> {
        Ok(Secret::Absent)
    }

    fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<Secret, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Secret, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Secret::Absent)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Secret, A::Error> {
        while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Secret::Ref)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(SecretVisitor)
    }
}

/// `openclaw.json` `env`: the variable names it sets to a non-empty string
/// (`env.vars.<NAME>` and `env.<NAME>`, `collectConfigRuntimeEnvVars`),
/// never the values.
#[derive(Debug, Default)]
struct EnvNames(BTreeSet<String>);

/// One `env` member: a value (set or not) or the `vars` map.
enum EnvMember {
    Value(Secret),
    Vars(Vec<(String, Secret)>),
}

impl<'de> Deserialize<'de> for EnvMember {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EnvMember;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<EnvMember, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = a.next_entry::<String, Secret>()? {
                    out.push((k, v));
                }
                Ok(EnvMember::Vars(out))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<EnvMember, E> {
                SecretVisitor.visit_str(v).map(EnvMember::Value)
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<EnvMember, E> {
                SecretVisitor.visit_string(v).map(EnvMember::Value)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_unit<E: de::Error>(self) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_none<E: de::Error>(self) -> Result<EnvMember, E> {
                Ok(EnvMember::Value(Secret::Absent))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<EnvMember, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(EnvMember::Value(Secret::Absent))
            }
        }
        d.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for EnvNames {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let members = BTreeMap::<String, EnvMember>::deserialize(d)?;
        let mut names = BTreeSet::new();
        for (k, m) in members {
            match (k.as_str(), m) {
                ("shellEnv", _) => {}
                ("vars", EnvMember::Vars(vars)) => names.extend(
                    vars.into_iter()
                        .filter(|(n, v)| v.literal() && is_env_name(n))
                        .map(|(n, _)| n),
                ),
                (_, EnvMember::Value(v)) if v.literal() && is_env_name(&k) => {
                    names.insert(k);
                }
                _ => {}
            }
        }
        Ok(Self(names))
    }
}

/// A JSON object read in document order, as OpenClaw (JavaScript) walks
/// one: `models.providers`, the model maps, the roster. A repeated key
/// keeps its first place and takes the last value, as `JSON5.parse`
/// leaves it.
#[derive(Debug, Clone)]
struct Ordered<T>(Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Ordered<T> {
    fn visit<'de, A: MapAccess<'de>>(mut a: A) -> Result<Self, A::Error>
    where
        T: Deserialize<'de>,
    {
        let mut out: Vec<(String, T)> = Vec::new();
        while let Some((k, v)) = a.next_entry::<String, T>()? {
            match out.iter_mut().find(|(n, _)| *n == k) {
                Some(e) => e.1 = v,
                None => out.push((k, v)),
            }
        }
        Ok(Self(out))
    }

    fn get(&self, key: &str) -> Option<&T> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn iter(&self) -> impl Iterator<Item = (&String, &T)> {
        self.0.iter().map(|(k, v)| (k, v))
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Ordered<T>, A::Error> {
                Ordered::visit(a)
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

// ---------------------------------------------------------------- Hermes

/// `auth.json` (`hermes_cli/auth.py` `_load_auth_store`), structure only:
/// members not named here (tokens, keys) are skipped while parsing.
#[derive(Deserialize, Default)]
struct HermesAuthStore {
    #[serde(default)]
    active_provider: Option<String>,
    #[serde(default)]
    providers: BTreeMap<String, HermesProviderState>,
    #[serde(default)]
    credential_pool: BTreeMap<String, Vec<HermesPoolRow>>,
}

/// `providers.<id>`: only how it signed in (`auth_method`, Nous).
#[derive(Deserialize, Default)]
struct HermesProviderState {
    #[serde(default)]
    auth_method: Option<String>,
}

/// One `credential_pool.<id>[]` row (`agent/credential_pool.py`
/// `PooledCredential`): its type and source, never its token.
#[derive(Deserialize, Default)]
struct HermesPoolRow {
    #[serde(default)]
    auth_type: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    last_status: Option<String>,
}

/// Hermes's provider aliases (`hermes_cli/auth.py` `_plugin_aliases`): the
/// built-in `_PROVIDER_ALIASES` table first (authoritative), then the
/// `aliases` the bundled `plugins/model-providers/<name>/` profiles declare
/// (`setdefault`, so a built-in entry wins), then GitHub Copilot's IDs and
/// aliases (`hermes_cli/left_core_migration.py` `_COPILOT_API`,
/// `_COPILOT_ACP`: Copilot left core for a plugin). Copied from the Hermes
/// source of 2026-11-11 (`b5f15a6d`) in table order; a name not here is
/// its own ID.
#[rustfmt::skip]
const HERMES_ALIASES: &[(&str, &str)] = &[
    // auth.py _PROVIDER_ALIASES
    ("glm", "zai"),
    ("z-ai", "zai"),
    ("z.ai", "zai"),
    ("zhipu", "zai"),
    ("google", "gemini"),
    ("google-gemini", "gemini"),
    ("google-ai-studio", "gemini"),
    ("x-ai", "xai"),
    ("x.ai", "xai"),
    ("grok", "xai"),
    ("xai-oauth", "xai-oauth"),
    ("x-ai-oauth", "xai-oauth"),
    ("grok-oauth", "xai-oauth"),
    ("xai-grok-oauth", "xai-oauth"),
    ("kimi", "kimi-coding"),
    ("kimi-for-coding", "kimi-coding"),
    ("moonshot", "kimi-coding"),
    ("kimi-cn", "kimi-coding-cn"),
    ("moonshot-cn", "kimi-coding-cn"),
    ("step", "stepfun"),
    ("stepfun-coding-plan", "stepfun"),
    ("arcee-ai", "arcee"),
    ("arceeai", "arcee"),
    ("gmi-cloud", "gmi"),
    ("gmicloud", "gmi"),
    ("actual-computer", "actual"),
    ("actualcomputer", "actual"),
    ("aci", "actual"),
    ("minimax-china", "minimax-cn"),
    ("minimax_cn", "minimax-cn"),
    ("minimax-portal", "minimax-oauth"),
    ("minimax-global", "minimax-oauth"),
    ("minimax_oauth", "minimax-oauth"),
    ("alibaba_coding", "alibaba-coding-plan"),
    ("alibaba-coding", "alibaba-coding-plan"),
    ("alibaba_coding_plan", "alibaba-coding-plan"),
    ("claude", "anthropic"),
    ("claude-code", "anthropic"),
    ("aigateway", "ai-gateway"),
    ("vercel", "ai-gateway"),
    ("vercel-ai-gateway", "ai-gateway"),
    ("opencode", "opencode-zen"),
    ("zen", "opencode-zen"),
    ("qwen-portal", "qwen-oauth"),
    ("qwen-cli", "qwen-oauth"),
    ("qwen-oauth", "qwen-oauth"),
    ("hf", "huggingface"),
    ("hugging-face", "huggingface"),
    ("huggingface-hub", "huggingface"),
    ("mimo", "xiaomi"),
    ("xiaomi-mimo", "xiaomi"),
    ("tencent", "tencent-tokenhub"),
    ("tokenhub", "tencent-tokenhub"),
    ("tencent-cloud", "tencent-tokenhub"),
    ("tencentmaas", "tencent-tokenhub"),
    ("tokenplan", "tencent-tokenplan"),
    ("tencent-lkeap", "tencent-tokenplan"),
    ("aws", "bedrock"),
    ("aws-bedrock", "bedrock"),
    ("amazon-bedrock", "bedrock"),
    ("amazon", "bedrock"),
    ("go", "opencode-go"),
    ("opencode-go-sub", "opencode-go"),
    ("kilo", "kilocode"),
    ("kilo-code", "kilocode"),
    ("kilo-gateway", "kilocode"),
    ("lmstudio", "lmstudio"),
    ("lm-studio", "lmstudio"),
    ("lm_studio", "lmstudio"),
    ("chatgpt", "openai-codex"),
    ("chatgpt-codex", "openai-codex"),
    ("local", "custom"),
    ("ollama", "custom"),
    ("ollama_cloud", "ollama-cloud"),
    ("vllm", "custom"),
    ("llamacpp", "custom"),
    ("llama.cpp", "custom"),
    ("llama-cpp", "custom"),
    // plugins/model-providers/*/__init__.py `aliases=`
    ("claude-oauth", "anthropic"),
    ("dashscope-coding", "alibaba-coding-plan"),
    ("alibaba-coding-cn", "alibaba-coding-plan-cn"),
    ("dashscope-coding-cn", "alibaba-coding-plan-cn"),
    ("commandcode-chat", "commandcode"),
    ("commandcode-claude", "commandcode-anthropic"),
    ("azure", "azure-foundry"),
    ("azure-ai-foundry", "azure-foundry"),
    ("azure-ai", "azure-foundry"),
    ("fireworks-ai", "fireworks"),
    ("fw", "fireworks"),
    ("deep-infra", "deepinfra"),
    ("deepinfra-ai", "deepinfra"),
    ("mini-max", "minimax"),
    ("minimax-oauth-io", "minimax-oauth"),
    ("nvidia-nim", "nvidia"),
    ("nim", "nvidia"),
    ("build-nvidia", "nvidia"),
    ("nemotron", "nvidia"),
    ("or", "openrouter"),
    ("nous-portal", "nous"),
    ("nousresearch", "nous"),
    ("codex", "openai-codex"),
    ("openai_codex", "openai-codex"),
    ("ramp-router", "router"),
    ("ramp", "router"),
    ("router.com", "router"),
    ("ai_gateway", "ai-gateway"),
    ("solar", "upstage"),
    ("dashscope", "alibaba"),
    ("alibaba-cloud", "alibaba"),
    ("qwen-dashscope", "alibaba"),
    ("aliyun", "alibaba"),
    ("dashscope-cn", "alibaba-cn"),
    ("alibaba-cloud-cn", "alibaba-cn"),
    ("dashscope-token-plan", "alibaba-token-plan"),
    ("dashscope-token-plan-cn", "alibaba-token-plan-cn"),
    ("deepseek-chat", "deepseek"),
    ("deep-seek", "deepseek"),
    ("nebius", "nebius-token-factory"),
    ("nebius-tokenfactory", "nebius-token-factory"),
    ("nebius-tf", "nebius-token-factory"),
    ("token-factory", "nebius-token-factory"),
    ("tokenfactory", "nebius-token-factory"),
    ("meta", "meta-ai"),
    ("muse", "meta-ai"),
    ("muse-spark", "meta-ai"),
    ("model-api", "meta-ai"),
    ("msl", "meta-ai"),
    ("novita-ai", "novita"),
    ("novitaai", "novita"),
    ("qwen", "qwen-oauth"),
    ("opencode_zen", "opencode-zen"),
    ("opencode_go", "opencode-go"),
    ("solstice-oauth", "solstice"),
    ("google-vertex", "vertex"),
    ("vertex-ai", "vertex"),
    ("gcp-vertex", "vertex"),
    ("vertexai", "vertex"),
    // left_core_migration.py _COPILOT_API, _COPILOT_ACP
    ("github-copilot", "copilot"),
    ("github-models", "copilot"),
    ("github-model", "copilot"),
    ("github", "copilot"),
    ("github-copilot-acp", "copilot-acp"),
    ("copilot-acp-agent", "copilot-acp"),
];

/// Hermes's canonical provider ID (`resolve_provider`: trimmed,
/// lowercased, then the alias table).
fn hermes_canonical(provider: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    HERMES_ALIASES
        .iter()
        .find(|(a, _)| *a == p)
        .map_or(p, |(_, c)| (*c).to_owned())
}

/// One `config.yaml` fallback entry, reduced to what the check needs.
struct HermesFallback {
    /// As written (Hermes lowercases and resolves aliases).
    provider: String,
    /// Where: `config.yaml fallback_providers[0]`, for the evidence.
    at: String,
    /// An inline `api_key` is set (its value is never kept).
    api_key: bool,
    /// That `api_key` starts `sk-ant-oat`: a Claude setup-token (OAuth,
    /// `credential_pool.py` `_normalize_pool_auth_type`), not an API key.
    api_key_oauth: bool,
    /// `key_env`, else `api_key_env`: a variable name, never a value.
    key_env: Option<String>,
}

/// What the check reads from `config.yaml`.
#[derive(Default)]
struct HermesConfig {
    /// `model.provider`.
    provider: Option<String>,
    /// The fallback chain (`hermes_cli/fallback_config.py`
    /// `get_fallback_chain`).
    fallbacks: Vec<HermesFallback>,
}

/// A YAML scalar as Python's `str(value or "").strip()` reads it: empty
/// for a missing, null, false, zero or non-scalar value.
fn py_str(y: &yaml_rust2::Yaml) -> String {
    use yaml_rust2::Yaml;
    match y {
        Yaml::String(s) => s.trim().to_owned(),
        Yaml::Integer(i) if *i != 0 => i.to_string(),
        Yaml::Real(r) if r.parse::<f64>().is_ok_and(|f| f != 0.0) => r.trim().to_owned(),
        Yaml::Boolean(true) => "True".to_owned(),
        _ => String::new(),
    }
}

/// An inline key as [`py_str`] reads it, tested where it lies (never
/// copied): whether it is set, and whether it starts `sk-ant-oat` (a
/// Claude setup-token).
fn py_key_facts(y: &yaml_rust2::Yaml) -> (bool, bool) {
    use yaml_rust2::Yaml;
    match y {
        Yaml::String(s) => {
            let t = s.trim();
            (!t.is_empty(), t.starts_with("sk-ant-oat"))
        }
        Yaml::Integer(i) => (*i != 0, false),
        Yaml::Real(r) => (r.parse::<f64>().is_ok_and(|f| f != 0.0), false),
        Yaml::Boolean(b) => (*b, false),
        _ => (false, false),
    }
}

impl HermesConfig {
    /// `model.provider` and the fallback entries from the first document:
    /// `fallback_providers` first, then the legacy `fallback_model`, each a
    /// mapping or a list of them, an entry counting only with a provider
    /// and a model (`fallback_config.py` `_iter_fallback_entries`,
    /// `get_fallback_chain`; the gateway's `_load_fallback_model` and
    /// `_refresh_fallback_model`, `gateway/run_config_loaders.py`, give
    /// the agent this chain, and `agent/chat_completion_helpers.py`
    /// `try_activate_fallback` walks it when the primary fails).
    fn from_yaml(doc: &yaml_rust2::Yaml) -> Self {
        use yaml_rust2::Yaml;
        let provider = doc["model"]["provider"].as_str().map(str::to_owned);
        let mut fallbacks = Vec::new();
        for key in ["fallback_providers", "fallback_model"] {
            let v = &doc[key];
            let items: Vec<(String, &Yaml)> = match v {
                Yaml::Hash(_) => vec![(format!("config.yaml {key}"), v)],
                Yaml::Array(a) => a
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (format!("config.yaml {key}[{i}]"), e))
                    .collect(),
                _ => continue,
            };
            for (at, e) in items {
                if !matches!(e, Yaml::Hash(_)) {
                    continue;
                }
                let provider = py_str(&e["provider"]);
                if provider.is_empty() || py_str(&e["model"]).is_empty() {
                    continue;
                }
                let key_env = [py_str(&e["key_env"]), py_str(&e["api_key_env"])]
                    .into_iter()
                    .find(|n| !n.is_empty())
                    .filter(|n| is_env_name(n));
                let (api_key, api_key_oauth) = py_key_facts(&e["api_key"]);
                fallbacks.push(HermesFallback {
                    provider,
                    at,
                    api_key,
                    api_key_oauth,
                    key_env,
                });
            }
        }
        Self {
            provider,
            fallbacks,
        }
    }
}

/// Zero every string in a parsed YAML tree as it is dropped (iteratively,
/// so a deep tree can't overflow the stack).
fn zero_yaml(docs: Vec<yaml_rust2::Yaml>) {
    use yaml_rust2::Yaml;
    let mut stack = docs;
    while let Some(y) = stack.pop() {
        match y {
            Yaml::String(mut s) | Yaml::Real(mut s) => s.zeroize(),
            Yaml::Array(a) => stack.extend(a),
            Yaml::Hash(h) => {
                for (k, v) in h {
                    stack.push(k);
                    stack.push(v);
                }
            }
            _ => {}
        }
    }
}

/// The subscription logins the shared agent's Hermes turns can use, from
/// the home at `root` (`<data dir>/connector/batonly-shared/hermes/<id>`).
///
/// The provider is `config.yaml` `model.provider` (aliases resolved); when
/// that is missing or `auto`, `HERMES_INFERENCE_PROVIDER` from the home's
/// `.env`, then `auth.json` `active_provider`
/// (`hermes_cli/runtime_provider.py` `resolve_requested_provider`,
/// `hermes_cli/auth.py` `resolve_provider`). Then every fallback entry
/// ([`HermesConfig::from_yaml`]) goes through the same check, since Hermes
/// switches to them when the primary fails (an `auto` entry resolves like
/// the primary, already checked). The check, per provider:
/// - `openai-codex`, `xai-oauth`, `qwen-oauth`, `minimax-oauth`,
///   `solstice`, `copilot`, `copilot-acp`: OAuth-only providers (`auth.py`
///   `_REGISTRY_ROWS` and the plugin profiles' `oauth_*` auth types, and
///   Copilot), a subscription whatever the files hold;
/// - `nous`: a subscription unless `auth.json` `providers.nous.
///   auth_method` is `anonymous` (the free tier, `anon_auth.py`);
/// - `anthropic`: for a fallback entry with its own key (an inline
///   `api_key`, or a `key_env` / `api_key_env` the home's `.env` sets:
///   `fallback_config.py` `resolve_entry_api_key`), that key, which
///   `runtime_provider.py` `_explicit_anthropic` uses as given: an API
///   key, no warning, unless the inline key starts `sk-ant-oat` (a Claude
///   setup-token, so a Claude login). Otherwise the credential pool (`auth.json`
///   `credential_pool.anthropic`) when it has rows: any row not `dead`
///   with `auth_type: "oauth"` is a Claude login it can use (the pool
///   rotates through its rows, `exhausted` ones come back). Without rows,
///   the `.env` names in Hermes's order (`agent/anthropic_credentials.py`
///   `resolve_anthropic_token`): `ANTHROPIC_TOKEN` or
///   `CLAUDE_CODE_OAUTH_TOKEN` is a Claude login, `ANTHROPIC_API_KEY` an
///   API key, and nothing at all leaves only Claude Code's or Hermes's own
///   OAuth credentials.
#[must_use]
pub fn detect_hermes(root: &Path) -> Detection {
    let mut d = Detection::default();
    if !root.is_dir() {
        d.skip(format!(
            "the shared Hermes home {} is not written yet (the connector writes it when it starts)",
            shown_path(root)
        ));
        return d;
    }
    let config_path = root.join("config.yaml");
    let Some(mut config) = read_small(&config_path, &mut d) else {
        if !config_path.exists() {
            d.skip(format!("{} is missing", shown_path(&config_path)));
        }
        return d;
    };
    let parsed = yaml_rust2::YamlLoader::load_from_str(&config);
    config.zeroize();
    let Ok(docs) = parsed else {
        d.skip_file(&config_path, "not YAML");
        return d;
    };
    let cfg = docs
        .first()
        .map(HermesConfig::from_yaml)
        .unwrap_or_default();
    zero_yaml(docs);
    let env_path = root.join(".env");
    let (env, mut kept) =
        dotenv_scan(&env_path, &["HERMES_INFERENCE_PROVIDER"], &mut d).unwrap_or_default();
    let env_provider = kept.remove("HERMES_INFERENCE_PROVIDER");
    let auth: HermesAuthStore =
        read_json(&root.join("auth.json"), "Hermes", &mut d).unwrap_or_default();
    let mut source = "config.yaml model.provider";
    let mut provider = cfg
        .provider
        .filter(|p| !p.trim().is_empty() && !p.trim().eq_ignore_ascii_case("auto"));
    if provider.is_none() && env_provider.is_some() {
        provider = env_provider;
        source = ".env HERMES_INFERENCE_PROVIDER";
    }
    if provider.is_none() {
        provider.clone_from(&auth.active_provider);
        source = "auth.json active_provider";
    }
    let h = Hermes {
        auth: &auth,
        env: &env,
    };
    if let Some(p) = provider {
        h.check(&mut d, &p, source, false);
    }
    for f in &cfg.fallbacks {
        if hermes_canonical(&f.provider) == "auto" {
            continue;
        }
        let at = format!("{} provider", f.at);
        // `resolve_entry_api_key`: the inline key first. A setup-token
        // there is a Claude login, used as given.
        if f.api_key_oauth && hermes_canonical(&f.provider) == "anthropic" {
            d.push(
                SubscriptionProvider::AnthropicClaude,
                "anthropic",
                format!("{at}: anthropic; its inline api_key is a Claude setup-token (sk-ant-oat)"),
            );
            continue;
        }
        let own_key = f.api_key || f.key_env.as_ref().is_some_and(|n| env.contains(n));
        h.check(&mut d, &f.provider, &at, own_key);
    }
    d
}

/// The home's `auth.json` and `.env` names, for the per-provider check.
struct Hermes<'a> {
    auth: &'a HermesAuthStore,
    env: &'a BTreeSet<String>,
}

impl Hermes<'_> {
    /// `provider` (as written, at `source`): a subscription login its
    /// turns can use? `own_key`: a fallback entry's own key.
    fn check(&self, d: &mut Detection, provider: &str, source: &str, own_key: bool) {
        let id = hermes_canonical(provider);
        let shown = safe(&id);
        let oauth_only = match id.as_str() {
            "openai-codex" => Some(SubscriptionProvider::OpenaiCodex),
            "xai-oauth" => Some(SubscriptionProvider::XaiGrok),
            "qwen-oauth" => Some(SubscriptionProvider::QwenPortal),
            "minimax-oauth" => Some(SubscriptionProvider::MinimaxPortal),
            "solstice" => Some(SubscriptionProvider::GoogleGemini),
            "copilot" | "copilot-acp" => Some(SubscriptionProvider::GithubCopilot),
            _ => None,
        };
        if let Some(p) = oauth_only {
            d.push(p, &id, format!("{source}: {shown}, an OAuth-only provider"));
            return;
        }
        match id.as_str() {
            "nous" => {
                let anonymous = self
                    .auth
                    .providers
                    .get("nous")
                    .and_then(|s| s.auth_method.as_deref())
                    == Some("anonymous");
                if !anonymous {
                    d.push(
                        SubscriptionProvider::NousPortal,
                        &id,
                        format!("{source}: nous, signed in to Nous Portal"),
                    );
                }
            }
            "anthropic" if !own_key => self.anthropic(d, source),
            _ => {}
        }
    }

    fn anthropic(&self, d: &mut Detection, source: &str) {
        let rows: Vec<&HermesPoolRow> = self
            .auth
            .credential_pool
            .get("anthropic")
            .map(|r| {
                r.iter()
                    .filter(|r| r.last_status.as_deref() != Some("dead"))
                    .collect()
            })
            .unwrap_or_default();
        let has = |n: &str| self.env.contains(n);
        let evidence = if rows.is_empty() {
            if has("ANTHROPIC_TOKEN") || has("CLAUDE_CODE_OAUTH_TOKEN") {
                Some(
                    ".env sets ANTHROPIC_TOKEN or CLAUDE_CODE_OAUTH_TOKEN (a Claude login token)"
                        .to_owned(),
                )
            } else if has("ANTHROPIC_API_KEY") {
                None
            } else {
                Some(
                    "no ANTHROPIC_API_KEY, so Hermes uses Claude Code's or its own Claude login"
                        .to_owned(),
                )
            }
        } else {
            // `PooledCredential` defaults a missing type to `api_key`.
            rows.iter()
                .find(|r| r.auth_type.as_deref() == Some("oauth"))
                .map(|r| {
                    format!(
                        "auth.json credential_pool.anthropic has a live auth_type oauth row (source {})",
                        safe(r.source.as_deref().unwrap_or("manual"))
                    )
                })
        };
        if let Some(e) = evidence {
            d.push(
                SubscriptionProvider::AnthropicClaude,
                "anthropic",
                format!("{source}: anthropic; {e}"),
            );
        }
    }
}

// -------------------------------------------------------------- OpenClaw

/// Where the shared agent's OpenClaw config and state are. Owned, so the
/// check can run on a blocking thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenClawScope {
    /// `openclaw.json`.
    pub config_path: PathBuf,
    /// OpenClaw's state directory ([`openclaw_state_dir`]).
    pub state_dir: PathBuf,
    /// The shared agent's ID (as in `connector.toml`).
    pub agent_id: String,
    /// OpenClaw's effective home, for `~` in paths ([`openclaw_home`]).
    pub home: Option<PathBuf>,
    /// `$OPENCLAW_AGENT_DIR` (trimmed, `~` expanded), OpenClaw's shared
    /// main folder when no inherited owner is configured (read as well as
    /// `main`'s folder).
    pub agent_dir_env: Option<PathBuf>,
    /// Whether `$OPENCLAW_STATE_DIR` is set at all (OpenClaw then skips
    /// `gateway.env` for a state directory that is not the default one).
    pub state_dir_env_set: bool,
}

impl OpenClawScope {
    /// The scope for `config_path` and `agent_id`, with the state
    /// directory from `explicit` (`[runtime] state_dir`) or the
    /// environment `env` reads. `None` with no home to find it in.
    #[must_use]
    pub fn resolve(
        explicit: Option<&Path>,
        config_path: &Path,
        agent_id: &str,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Option<Self> {
        let home = openclaw_home(env);
        // `resolveSharedMainAuthAgentDir`: `env.OPENCLAW_AGENT_DIR?.trim()`,
        // then `resolveUserPath`.
        let agent_dir_env = env("OPENCLAW_AGENT_DIR")
            .map(|v| v.to_string_lossy().trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(|v| expand_home(&v, home.as_deref()));
        Some(Self {
            config_path: config_path.to_path_buf(),
            state_dir: openclaw_state_dir(explicit, config_path, env)?,
            agent_id: agent_id.to_owned(),
            agent_dir_env,
            state_dir_env_set: env("OPENCLAW_STATE_DIR").is_some(),
            home,
        })
    }
}

/// A set environment value as OpenClaw reads one (`normalizeHomeDirValue`:
/// trimmed, not empty, not `undefined` or `null`).
fn env_value(env: &dyn Fn(&str) -> Option<OsString>, k: &str) -> Option<String> {
    let v = env(k)?;
    let v = v.to_string_lossy();
    let t = v.trim();
    (!t.is_empty() && t != "undefined" && t != "null").then(|| t.to_owned())
}

/// OpenClaw's effective home (`home-dir.ts` `resolveEffectiveHomeDir`):
/// `$OPENCLAW_HOME` (a leading `~` is the OS home), else `$HOME`, else
/// `$USERPROFILE`.
#[must_use]
pub fn openclaw_home(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let os_home = env_value(env, "HOME").or_else(|| env_value(env, "USERPROFILE"));
    match env_value(env, "OPENCLAW_HOME") {
        Some(h) if h == "~" || h.starts_with("~/") || h.starts_with("~\\") => {
            os_home.map(|o| expand_home(&h, Some(Path::new(&o))))
        }
        Some(h) => Some(PathBuf::from(h)),
        None => os_home.map(PathBuf::from),
    }
}

/// A user path as OpenClaw resolves one (`resolveUserPath`): trimmed, a
/// leading `~`, `~/` or `~\` is `home`.
fn expand_home(p: &str, home: Option<&Path>) -> PathBuf {
    let t = p.trim();
    if let Some(h) = home {
        if t == "~" {
            return h.to_path_buf();
        }
        if let Some(rest) = t.strip_prefix("~/").or_else(|| t.strip_prefix("~\\")) {
            return h.join(rest);
        }
    }
    PathBuf::from(t)
}

/// OpenClaw's state directory for the subscription check: `explicit`
/// (`[runtime] state_dir`), else `$OPENCLAW_STATE_DIR`, else the folder
/// holding `config_path` when it is `.openclaw` or a profile's
/// `.openclaw-<name>` (the gateway's own state then), else
/// `<home>/.openclaw` with OpenClaw's effective home (`state-dir.ts`
/// `resolveStateDir`). `~` is expanded. `None` with no home.
#[must_use]
pub fn openclaw_state_dir(
    explicit: Option<&Path>,
    config_path: &Path,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let home = openclaw_home(env);
    if let Some(p) = explicit {
        return Some(match p.to_str() {
            Some(s) => expand_home(s, home.as_deref()),
            None => p.to_path_buf(),
        });
    }
    if let Some(p) = env_value(env, "OPENCLAW_STATE_DIR") {
        return Some(expand_home(&p, home.as_deref()));
    }
    if let Some(dir) = config_path.parent()
        && dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == ".openclaw" || n.starts_with(".openclaw-"))
    {
        return Some(dir.to_path_buf());
    }
    home.map(|h| h.join(".openclaw"))
}

/// A config value that should have one shape: `Ok` when it has it,
/// `Other` when it is something else (OpenClaw then ignores it, so it
/// is never a parse error here), `Missing` when the member is absent.
/// Read without buffering: a value of another shape is skipped as it is
/// read, never kept.
#[derive(Debug, Clone, Default)]
enum Lenient<T> {
    #[default]
    Missing,
    Ok(T),
    Other,
}

impl<T> Lenient<T> {
    fn get(&self) -> Option<&T> {
        match self {
            Self::Ok(t) => Some(t),
            Self::Missing | Self::Other => None,
        }
    }
}

impl Lenient<String> {
    /// The text, trimmed, when it is a non-empty string.
    fn text(&self) -> Option<&str> {
        self.get().map(|s| s.trim()).filter(|s| !s.is_empty())
    }
}

/// How a [`Lenient`] value of type `Self` is read from each JSON shape;
/// `None` (the default for every shape) is [`Lenient::Other`].
trait Shape: Sized {
    fn from_str(_: &str) -> Option<Self> {
        None
    }

    fn from_bool(_: bool) -> Option<Self> {
        None
    }

    fn from_map<'de, A: MapAccess<'de>>(mut a: A) -> Result<Option<Self>, A::Error> {
        while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn from_seq<'de, A: SeqAccess<'de>>(mut a: A) -> Result<Option<Self>, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

impl Shape for String {
    fn from_str(s: &str) -> Option<Self> {
        Some(s.to_owned())
    }
}

impl Shape for bool {
    fn from_bool(b: bool) -> Option<Self> {
        Some(b)
    }
}

/// A list: its members of the right shape (`Other` ones stay, as
/// [`Lenient::Other`]).
impl<T: Shape> Shape for Vec<Lenient<T>> {
    fn from_seq<'de, A: SeqAccess<'de>>(mut a: A) -> Result<Option<Self>, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = a.next_element::<Lenient<T>>()? {
            out.push(v);
        }
        Ok(Some(out))
    }
}

impl<T: Shape> Shape for Ordered<Lenient<T>> {
    fn from_map<'de, A: MapAccess<'de>>(a: A) -> Result<Option<Self>, A::Error> {
        Ordered::visit(a).map(Some)
    }
}

/// An object read into a struct whose members are all [`Lenient`] (so it
/// never fails on a member's shape).
macro_rules! object_shape {
    ($($t:ty),* $(,)?) => {$(
        impl Shape for $t {
            fn from_map<'de, A: MapAccess<'de>>(a: A) -> Result<Option<Self>, A::Error> {
                <$t>::deserialize(de::value::MapAccessDeserializer::new(a)).map(Some)
            }
        }
    )*};
}

struct LenientVisitor<T>(std::marker::PhantomData<T>);

impl<'de, T: Shape> Visitor<'de> for LenientVisitor<T> {
    type Value = Lenient<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Lenient<T>, E> {
        Ok(T::from_str(v).map_or(Lenient::Other, Lenient::Ok))
    }

    fn visit_string<E: de::Error>(self, mut v: String) -> Result<Lenient<T>, E> {
        let out = self.visit_str(&v);
        v.zeroize();
        out
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Lenient<T>, E> {
        Ok(T::from_bool(v).map_or(Lenient::Other, Lenient::Ok))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Lenient<T>, E> {
        Ok(Lenient::Other)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Lenient<T>, E> {
        Ok(Lenient::Other)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Lenient<T>, E> {
        Ok(Lenient::Other)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Lenient<T>, E> {
        Ok(Lenient::Other)
    }

    fn visit_none<E: de::Error>(self) -> Result<Lenient<T>, E> {
        Ok(Lenient::Other)
    }

    fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<Lenient<T>, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Lenient<T>, A::Error> {
        Ok(T::from_map(a)?.map_or(Lenient::Other, Lenient::Ok))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<Lenient<T>, A::Error> {
        Ok(T::from_seq(a)?.map_or(Lenient::Other, Lenient::Ok))
    }
}

impl<'de, T: Shape> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(LenientVisitor(std::marker::PhantomData))
    }
}

/// The parts of `openclaw.json` the check reads, as typed views: every
/// other member (channel tokens, gateway auth, the agents' other
/// settings) is skipped while parsing, `apiKey` is only [`Secret`], and
/// `env` only names.
///
/// A known member repeated in one object of these derived views (say
/// `agents` twice, or `model` twice in an entry) fails the parse (serde's
/// duplicate field) where `JSON5.parse` takes the last value. Left so on
/// purpose: the outcome is a visible SKIP (`openclaw.json` "not the JSON5
/// OpenClaw reads", a not-checked line), never a silent miss. Maps read
/// as [`Ordered`] take the last value, as JSON5 does; the stores' JSON
/// views fail the same visible way.
#[derive(Deserialize, Default)]
struct OcConfig {
    #[serde(default)]
    agents: Lenient<OcAgents>,
    #[serde(default)]
    auth: Lenient<OcAuthCfg>,
    #[serde(default)]
    models: Option<OcModels>,
    #[serde(default)]
    env: Option<EnvNames>,
}

/// `agents`: the defaults, the roster (`entries` or `list`) and its
/// ownership.
#[derive(Deserialize, Default)]
struct OcAgents {
    #[serde(default)]
    defaults: Lenient<OcAgentDefaults>,
    #[serde(default)]
    ownership: Lenient<String>,
    #[serde(default)]
    entries: Lenient<Ordered<Lenient<OcAgentEntry>>>,
    #[serde(default)]
    list: Lenient<Vec<Lenient<OcAgentEntry>>>,
}

/// `agents.defaults`.
#[derive(Deserialize, Default)]
struct OcAgentDefaults {
    #[serde(default)]
    model: Lenient<OcModelSetting>,
    #[serde(default)]
    models: Lenient<Ordered<Lenient<OcModelOpts>>>,
    #[serde(default, rename = "authInheritance")]
    auth_inheritance: Lenient<OcAuthInheritance>,
}

/// `agents.defaults.authInheritance`.
#[derive(Deserialize, Default)]
struct OcAuthInheritance {
    #[serde(default, rename = "agentId")]
    agent_id: Lenient<String>,
}

/// One roster entry.
#[derive(Deserialize, Default, Clone)]
struct OcAgentEntry {
    #[serde(default)]
    id: Lenient<String>,
    #[serde(default)]
    model: Lenient<OcModelSetting>,
    #[serde(default)]
    models: Lenient<Ordered<Lenient<OcModelOpts>>>,
    #[serde(default, rename = "agentDir")]
    agent_dir: Lenient<String>,
    #[serde(default)]
    default: Lenient<bool>,
}

/// A model setting: `"provider/model"` or `{primary, fallbacks}`.
#[derive(Clone)]
enum OcModelSetting {
    Ref(String),
    Object(OcModelObject),
}

#[derive(Deserialize, Default, Clone)]
struct OcModelObject {
    #[serde(default)]
    primary: Lenient<String>,
    #[serde(default)]
    fallbacks: Lenient<Vec<Lenient<String>>>,
}

impl Shape for OcModelSetting {
    fn from_str(s: &str) -> Option<Self> {
        Some(Self::Ref(s.to_owned()))
    }

    fn from_map<'de, A: MapAccess<'de>>(a: A) -> Result<Option<Self>, A::Error> {
        OcModelObject::from_map(a).map(|o| o.map(Self::Object))
    }
}

/// `<models map>.<ref>`: its alias and runtime.
#[derive(Deserialize, Default, Clone)]
struct OcModelOpts {
    #[serde(default)]
    alias: Lenient<String>,
    #[serde(default, rename = "agentRuntime")]
    agent_runtime: Lenient<OcRuntimePolicy>,
}

/// An `agentRuntime` policy: its `id`.
#[derive(Deserialize, Default, Clone)]
struct OcRuntimePolicy {
    #[serde(default)]
    id: Lenient<String>,
}

/// `auth`: the configured profiles (provider and mode) and order.
#[derive(Deserialize, Default)]
struct OcAuthCfg {
    #[serde(default)]
    profiles: Lenient<Ordered<Lenient<OcAuthProfileCfg>>>,
    #[serde(default)]
    order: Lenient<Ordered<Lenient<Vec<Lenient<String>>>>>,
}

/// `auth.profiles.<id>`.
#[derive(Deserialize, Default)]
struct OcAuthProfileCfg {
    #[serde(default)]
    provider: Lenient<String>,
    #[serde(default)]
    mode: Lenient<String>,
}

object_shape!(
    OcAgents,
    OcAgentDefaults,
    OcAuthInheritance,
    OcAgentEntry,
    OcModelObject,
    OcModelOpts,
    OcRuntimePolicy,
    OcAuthCfg,
    OcAuthProfileCfg,
);

#[derive(Deserialize, Default)]
struct OcModels {
    #[serde(default)]
    providers: Option<Ordered<OcProviderCfg>>,
}

/// `models.providers.<id>`.
#[derive(Deserialize, Default)]
struct OcProviderCfg {
    #[serde(default)]
    auth: Lenient<String>,
    #[serde(default, rename = "apiKey")]
    api_key: Secret,
    #[serde(default)]
    models: Option<Vec<OcProviderModel>>,
    #[serde(default, rename = "agentRuntime")]
    agent_runtime: Lenient<OcRuntimePolicy>,
}

/// `models.providers.<id>.models[]`.
#[derive(Deserialize, Default)]
struct OcProviderModel {
    #[serde(default)]
    id: Lenient<String>,
    #[serde(default, rename = "agentRuntime")]
    agent_runtime: Lenient<OcRuntimePolicy>,
}

/// A stored credential's expiry, for a `token` profile.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Expires {
    #[default]
    Missing,
    At(f64),
    Invalid,
}

/// One stored auth profile, reduced to what eligibility needs: provider,
/// type and whether OpenClaw could use it, never its secrets.
#[derive(Debug, Clone, Default)]
struct OcProfile {
    /// As stored (`claude-cli` and `anthropic` differ for the CLI runtime).
    provider: String,
    kind: Option<String>,
    /// `evaluateStoredCredentialEligibility` (`credential-state.ts`).
    usable: bool,
}

/// The secret-field facts of a stored profile.
#[allow(clippy::struct_excessive_bools)] // one flag per OpenClaw field
#[derive(Debug, Default, Clone, Copy)]
struct OcSecrets {
    key: bool,
    key_ref: bool,
    token: bool,
    token_ref: bool,
    access: bool,
    refresh: bool,
    expires: Expires,
}

impl OcProfile {
    /// OpenClaw 2026.11.3 `evaluateStoredCredentialEligibility`: an
    /// `api_key` needs a key or key ref, a `token` a token or token ref
    /// and an expiry that is missing or in the future, anything else (an
    /// `oauth`) an access or refresh token.
    fn new(provider: Option<String>, kind: Option<String>, s: OcSecrets) -> Self {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let usable = match kind.as_deref() {
            Some("api_key") => s.key || s.key_ref,
            Some("token") => {
                (s.token || s.token_ref)
                    && match s.expires {
                        Expires::Missing => true,
                        Expires::At(t) => t.is_finite() && t > 0.0 && t <= 8.64e15 && t > now_ms,
                        Expires::Invalid => false,
                    }
            }
            _ => s.access || s.refresh,
        };
        Self {
            provider: provider.unwrap_or_default(),
            kind,
            usable,
        }
    }
}

/// A legacy `auth-profiles.json`, parsed as a stream.
#[derive(Deserialize, Default)]
struct OcStoreFile {
    #[serde(default)]
    profiles: BTreeMap<String, OcProfileFile>,
    #[serde(default)]
    order: BTreeMap<String, Vec<String>>,
}

/// One profile in it: the secret fields are [`Secret`], set or not.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OcProfileFile {
    #[serde(default)]
    provider: Option<String>,
    /// `api_key`, `token` or `oauth`; very old files say `mode`.
    #[serde(default, rename = "type", alias = "mode")]
    kind: Option<String>,
    #[serde(default)]
    key: Secret,
    #[serde(default)]
    key_ref: Secret,
    #[serde(default)]
    token: Secret,
    #[serde(default)]
    token_ref: Secret,
    #[serde(default)]
    access: Secret,
    #[serde(default)]
    refresh: Secret,
    #[serde(default)]
    expires: Option<Value>,
}

impl From<OcProfileFile> for OcProfile {
    fn from(p: OcProfileFile) -> Self {
        let expires = match p.expires {
            None | Some(Value::Null) => Expires::Missing,
            Some(Value::Number(n)) => n.as_f64().map_or(Expires::Invalid, Expires::At),
            Some(_) => Expires::Invalid,
        };
        Self::new(
            p.provider,
            p.kind,
            OcSecrets {
                key: p.key.literal(),
                key_ref: p.key_ref.any(),
                token: p.token.literal(),
                token_ref: p.token_ref.any(),
                access: p.access.literal(),
                refresh: p.refresh.literal(),
                expires,
            },
        )
    }
}

/// One store's contents, merged.
#[derive(Default)]
struct OcAuth {
    profiles: BTreeMap<String, OcProfile>,
    order: BTreeMap<String, Vec<String>>,
    /// Which file each profile came from (a path, for the evidence).
    sources: BTreeMap<String, String>,
}

impl OcAuth {
    fn from(
        profiles: BTreeMap<String, OcProfile>,
        order: BTreeMap<String, Vec<String>>,
        file: &Path,
    ) -> Self {
        let sources = profiles
            .keys()
            .map(|k| (k.clone(), shown_path(file)))
            .collect();
        Self {
            profiles,
            order,
            sources,
        }
    }

    /// `over` wins, profile by profile (`mergeAuthProfileStores`).
    fn merge(mut self, over: Self) -> Self {
        self.profiles.extend(over.profiles);
        self.order.extend(over.order);
        self.sources.extend(over.sources);
        self
    }
}

/// OpenClaw's provider ID for credentials (`resolveProviderIdForAuth`):
/// lowercased, then the bundled plugins' auth aliases (`providerAuthAliases`
/// and `deprecatedChoiceIds` in `extensions/{anthropic,minimax,xai}/
/// openclaw.plugin.json`), plus the legacy Codex IDs `openclaw doctor`
/// rewrites to `openai` (`auth-profile-repair`, `codex-route-warnings`).
fn oc_auth_provider(p: &str) -> String {
    let p = p.trim().to_ascii_lowercase();
    match p.as_str() {
        "openai-codex" | "codex-cli" | "codex" => "openai".to_owned(),
        "claude-cli" => "anthropic".to_owned(),
        "x-ai" => "xai".to_owned(),
        "minimax-cn"
        | "minimax-api"
        | "minimax-cloud"
        | "minimax-api-lightning"
        | "minimax-api-key-cn" => "minimax".to_owned(),
        "minimax-portal-cn" => "minimax-portal".to_owned(),
        _ => p,
    }
}

/// The subscription a login of `kind` for `provider` (an auth provider ID)
/// is. `None`: not a personal plan (an API key; OpenRouter's OAuth mints a
/// plain usage key; a pasted token for another provider).
fn oc_subscription(provider: &str, kind: &str) -> Option<SubscriptionProvider> {
    match (provider, kind) {
        ("anthropic", "oauth" | "token") => Some(SubscriptionProvider::AnthropicClaude),
        // Any Copilot credential is a GitHub Copilot plan.
        ("github-copilot", _) => Some(SubscriptionProvider::GithubCopilot),
        ("openrouter", _) => None,
        (p, "oauth") => Some(match p {
            "openai" => SubscriptionProvider::OpenaiCodex,
            "minimax-portal" => SubscriptionProvider::MinimaxPortal,
            "xai" => SubscriptionProvider::XaiGrok,
            "qwen-portal" => SubscriptionProvider::QwenPortal,
            "google" | "google-gemini-cli" | "google-antigravity" => {
                SubscriptionProvider::GoogleGemini
            }
            _ => SubscriptionProvider::OtherOauth,
        }),
        _ => None,
    }
}

/// The environment variables OpenClaw reads a provider's credential from,
/// in its order, for the providers where one can be a subscription
/// (`secrets/provider-env-vars.ts` `CORE_PROVIDER_AUTH_ENV_VAR_CANDIDATES`
/// and the plugins' `setup.providers[].envVars`). A name with
/// `OAUTH_TOKEN` is an OAuth login (`model-auth-provider.ts`
/// `resolveEnvAuth`). `CLAUDE_CODE_OAUTH_TOKEN` is not one OpenClaw reads:
/// it clears it for the `claude-cli` runtime (`CLAUDE_CLI_CLEAR_ENV`).
/// Chutes is the external `@openclaw/chutes-provider` plugin
/// (`envVars: ["CHUTES_API_KEY", "CHUTES_OAUTH_TOKEN"]` in OpenClaw's
/// official provider catalog): its OAuth token is `other_oauth`.
fn oc_env_candidates(provider: &str) -> &'static [&'static str] {
    match provider {
        "anthropic" => &["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
        "github-copilot" => &["COPILOT_GITHUB_TOKEN"],
        "minimax-portal" => &["MINIMAX_OAUTH_TOKEN", "MINIMAX_API_KEY"],
        "chutes" => &["CHUTES_API_KEY", "CHUTES_OAUTH_TOKEN"],
        _ => &[],
    }
}

/// OpenClaw's `splitTrailingAuthProfile` (`dist/model-ref-profile-*.mjs`,
/// `src/agents/model-ref-profile.ts`): the profile is after the first `@`
/// that follows the last `/`, except that an 8-digit date (`@20250101`) or
/// a quantisation suffix (`@q4_k_m`, `@iq3`, `@8bit`) is part of the model
/// and the next `@` is tried.
fn split_trailing_auth_profile(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let after_slash = trimmed.rfind('/').map_or(0, |i| i + 1);
    let Some(mut at) = trimmed[after_slash..].find('@').map(|i| i + after_slash) else {
        return (trimmed.to_owned(), None);
    };
    if at == 0 {
        return (trimmed.to_owned(), None);
    }
    for suffix in [is_date_suffix as fn(&str) -> bool, is_quant_suffix] {
        if !suffix(&trimmed[at + 1..]) {
            continue;
        }
        match trimmed[at + 1..].find('@') {
            None => return (trimmed.to_owned(), None),
            Some(i) => at = at + 1 + i,
        }
    }
    let model = trimmed[..at].trim();
    let profile = trimmed[at + 1..].trim();
    if model.is_empty() || profile.is_empty() {
        return (trimmed.to_owned(), None);
    }
    (model.to_owned(), Some(profile.to_owned()))
}

/// `/^\d{8}(?:@|$)/`.
fn is_date_suffix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 8 && b[..8].iter().all(u8::is_ascii_digit) && (b.len() == 8 || b[8] == b'@')
}

/// `/^(?:i?q\d+(?:_[a-z0-9]+)*|\d+bit)(?:@|$)/i` (`@q4_k_m`, `@iq3`,
/// `@q4_8bit`, `@8bit`): the text up to the next `@` is either form.
fn is_quant_suffix(s: &str) -> bool {
    let head = s.split('@').next().unwrap_or("").to_ascii_lowercase();
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit());
    let bits = head.strip_suffix("bit").is_some_and(digits);
    let q = head.strip_prefix('i').unwrap_or(&head);
    let quant = q.strip_prefix('q').is_some_and(|rest| {
        let mut parts = rest.split('_');
        parts.next().is_some_and(digits)
            && parts.all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric()))
    });
    bits || quant
}

/// A model setting's primary (`resolvePrimaryStringValue`): a string or
/// `{primary}`, trimmed, not empty.
fn oc_primary(v: &Lenient<OcModelSetting>) -> Option<String> {
    let s = match v.get()? {
        OcModelSetting::Ref(s) => s.as_str(),
        OcModelSetting::Object(o) => o.primary.get()?.as_str(),
    };
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// The strings in a list (other members skipped).
fn oc_strings(v: &[Lenient<String>]) -> Vec<String> {
    v.iter().filter_map(Lenient::get).cloned().collect()
}

/// The agent's own fallback list, when its model setting has one
/// (`agent-scope.ts` `resolveSelectedModelFallbacksOverride`): a string
/// model, or an object with a primary and no `fallbacks`, means none; an
/// object with `fallbacks` means those; no model means the defaults'.
fn oc_fallbacks_override(raw: &Lenient<OcModelSetting>) -> Option<Vec<String>> {
    match raw.get()? {
        OcModelSetting::Ref(_) => oc_primary(raw).map(|_| Vec::new()),
        OcModelSetting::Object(o) => match &o.fallbacks {
            Lenient::Missing => oc_primary(raw).map(|_| Vec::new()),
            Lenient::Ok(a) => Some(oc_strings(a)),
            Lenient::Other => None,
        },
    }
}

/// A model the shared agent's turns can run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OcModel {
    /// Lowercased (`normalizeProviderId`).
    provider: String,
    model: String,
    /// The primary's `@<profile>`: the profile the session starts on.
    pin: Option<String>,
    /// `model` or `fallback model`, for the evidence.
    role: &'static str,
}

impl OcModel {
    fn shown(&self) -> String {
        safe(&format!("{}/{}", self.provider, self.model))
    }
}

/// `parseModelRef`: `provider/model`, or a bare model on `default`.
fn oc_parse_ref(raw: &str, default: &str) -> Option<(String, String)> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("openrouter:auto") {
        return Some(("openrouter".to_owned(), "auto".to_owned()));
    }
    match t.split_once('/') {
        None => Some((default.trim().to_ascii_lowercase(), t.to_owned())),
        Some((p, m)) => {
            let (p, m) = (p.trim(), m.trim());
            (!p.is_empty() && !m.is_empty()).then(|| (p.to_ascii_lowercase(), m.to_owned()))
        }
    }
}

/// OpenClaw's default model when none is set (`agents/defaults.ts`).
const OC_DEFAULT_PROVIDER: &str = "openai";
const OC_DEFAULT_MODEL: &str = "gpt-6-astra";

/// The live runtime ID a policy names (`agent-runtime-id.ts`
/// `normalizeOptionalAgentRuntimeId`).
fn oc_runtime_id(policy: &Lenient<OcRuntimePolicy>) -> Option<String> {
    let id = policy.get()?.id.get()?.trim().to_ascii_lowercase();
    match id.as_str() {
        "" => None,
        "pi" => Some("openclaw".to_owned()),
        "codex-app-server" => Some("codex".to_owned()),
        _ => Some(id),
    }
}

/// The runtime ID a models-map entry names.
fn oc_opts_runtime(v: &Lenient<OcModelOpts>) -> Option<String> {
    oc_runtime_id(&v.get()?.agent_runtime)
}

type ModelMap = Ordered<Lenient<OcModelOpts>>;

/// The shared agent's view of `openclaw.json`.
struct Oc<'a> {
    scope: &'a OpenClawScope,
    cfg: OcConfig,
    /// The shared agent's roster entry (empty when it has none).
    entry: OcAgentEntry,
    store: Option<OcAuth>,
    /// Variable names set in OpenClaw's `.env` files and `env`, and where.
    env: Option<BTreeMap<String, String>>,
}

/// The roster (`agent-roster.ts` `readAgentRosterProperty`): `entries`
/// (keyed) wins over `list`; members that are not objects are skipped.
fn oc_roster(agents: Option<&OcAgents>) -> Option<Vec<(String, &OcAgentEntry)>> {
    let a = agents?;
    match &a.entries {
        Lenient::Ok(m) => {
            return Some(
                m.iter()
                    .filter_map(|(k, v)| v.get().map(|e| (k.clone(), e)))
                    .collect(),
            );
        }
        Lenient::Other => return Some(Vec::new()),
        Lenient::Missing => {}
    }
    match &a.list {
        Lenient::Missing => None,
        Lenient::Other => Some(Vec::new()),
        Lenient::Ok(l) => Some(
            l.iter()
                .filter_map(Lenient::get)
                .map(|e| (e.id.get().cloned().unwrap_or_default(), e))
                .collect(),
        ),
    }
}

impl Oc<'_> {
    fn agents(&self) -> Option<&OcAgents> {
        self.cfg.agents.get()
    }

    fn defaults(&self) -> Option<&OcAgentDefaults> {
        self.agents()?.defaults.get()
    }

    fn provider_cfg(&self, provider: &str) -> Option<&OcProviderCfg> {
        let ps = &self.cfg.models.as_ref()?.providers.as_ref()?.0;
        ps.iter()
            .find(|(k, _)| k.trim() == provider)
            .or_else(|| {
                ps.iter()
                    .find(|(k, _)| k.trim().to_ascii_lowercase() == provider)
            })
            .map(|(_, v)| v)
    }

    /// `[defaults.models, entry.models]` (`listConfiguredModelMaps`).
    fn model_maps(&self) -> [Option<&ModelMap>; 2] {
        [
            self.defaults().and_then(|d| d.models.get()),
            self.entry.models.get(),
        ]
    }

    /// `listModelAliasCandidates`: `(key, alias)` with the alias lowercased
    /// (an alias that is not a string never matches).
    fn aliases(&self) -> Vec<(String, String)> {
        self.model_maps()
            .into_iter()
            .flatten()
            .flat_map(Ordered::iter)
            .filter(|(k, _)| !k.trim().ends_with("/*"))
            .filter_map(|(k, v)| {
                let a = v.get()?.alias.get()?;
                Some((k.clone(), a.trim().to_ascii_lowercase()))
            })
            .collect()
    }

    /// `findModelAliasCandidate` (the last one wins).
    fn alias(&self, name: &str) -> Option<String> {
        let n = name.trim().to_ascii_lowercase();
        if n.is_empty() {
            return None;
        }
        self.aliases()
            .into_iter()
            .rev()
            .find(|(_, a)| *a == n)
            .map(|(k, _)| k)
    }

    /// `inferUniqueProviderFromConfiguredModels`: the one provider whose
    /// model maps (the entry's first, alone) or `models.providers.*.models`
    /// name `model` (exact IDs before case-folded ones).
    fn infer_provider(&self, model: &str) -> Option<String> {
        let m = model.trim();
        let pick = |pairs: &[(String, String)]| -> Option<Option<String>> {
            let exact: BTreeSet<&String> = pairs
                .iter()
                .filter(|(_, id)| id.trim() == m)
                .map(|(p, _)| p)
                .collect();
            let folded: BTreeSet<&String> = pairs
                .iter()
                .filter(|(_, id)| id.trim() != m && id.trim().eq_ignore_ascii_case(m))
                .map(|(p, _)| p)
                .collect();
            let found = if exact.is_empty() { folded } else { exact };
            if found.is_empty() {
                return None;
            }
            Some(if found.len() == 1 {
                found.into_iter().next().cloned()
            } else {
                None
            })
        };
        let keys = |map: Option<&ModelMap>| -> Vec<(String, String)> {
            map.into_iter()
                .flat_map(Ordered::iter)
                .map(|(k, _)| k.trim())
                .filter(|k| k.contains('/') && !k.ends_with("/*"))
                .filter_map(|k| oc_parse_ref(k, OC_DEFAULT_PROVIDER))
                .collect()
        };
        let maps = self.model_maps();
        if let Some(found) = pick(&keys(maps[1])) {
            return found;
        }
        let mut pairs = keys(maps[0]);
        if let Some(ps) = self.cfg.models.as_ref().and_then(|m| m.providers.as_ref()) {
            for (p, c) in &ps.0 {
                for e in c.models.iter().flatten() {
                    if let Some(id) = e.id.get() {
                        pairs.push((p.trim().to_ascii_lowercase(), id.clone()));
                    }
                }
            }
        }
        pick(&pairs).flatten()
    }

    /// The primary model (`model-selection-shared.ts`
    /// `resolveConfiguredModelRef`): the entry's model, else the
    /// defaults'; an alias resolves (`agents.defaults.models` and the
    /// entry's `models`, `<ref>: {alias}`); a bare model takes the one
    /// provider the config names it under, else `openai`. With no model
    /// at all, the first `models.providers` entry with models, else
    /// OpenClaw's default `openai/gpt-6-astra`
    /// (`resolveConfiguredProviderFallback`).
    fn primary(&self) -> OcModel {
        let raw = oc_primary(&self.entry.model)
            .or_else(|| self.defaults().and_then(|d| oc_primary(&d.model)));
        let Some(raw) = raw else {
            return self.implicit_primary();
        };
        let (without, pin) = split_trailing_auth_profile(&raw);
        let mk = |(provider, model): (String, String)| OcModel {
            provider,
            model,
            pin: pin.clone(),
            role: "model",
        };
        if pin.is_some()
            && let Some(key) = self.alias(&raw).or_else(|| self.alias(&without))
            && let Some(r) = oc_parse_ref(&key, OC_DEFAULT_PROVIDER)
        {
            return mk(r);
        }
        let has_slash_ref = |s: &str| {
            let t = s.trim();
            t.find('/').is_some_and(|i| i > 0 && i < t.len() - 1)
        };
        if pin.is_none()
            && let Some(key) = self.alias(&raw)
            && (!has_slash_ref(&without) || has_slash_ref(&key))
            && let Some(r) = oc_parse_ref(&key, OC_DEFAULT_PROVIDER)
        {
            return mk(r);
        }
        // A bare model: its provider inferred from the whole text, pin and
        // all, as OpenClaw does (`inferUniqueProviderFromConfiguredModels`
        // on `trimmed`); the pin never goes into the model shown.
        if !raw.contains('/') {
            let p = self
                .infer_provider(&raw)
                .unwrap_or_else(|| OC_DEFAULT_PROVIDER.to_owned());
            return mk((p, without.clone()));
        }
        match oc_parse_ref(&without, OC_DEFAULT_PROVIDER) {
            Some(r) => mk(r),
            None => self.implicit_primary(),
        }
    }

    fn implicit_primary(&self) -> OcModel {
        let (provider, model) = self
            .cfg
            .models
            .as_ref()
            .and_then(|m| m.providers.as_ref())
            .and_then(|ps| {
                let id_of = |e: &OcProviderModel| e.id.get().filter(|s| !s.is_empty()).cloned();
                // The default provider already lists the default model.
                let default_listed = self.provider_cfg(OC_DEFAULT_PROVIDER).is_some_and(|c| {
                    c.models
                        .iter()
                        .flatten()
                        .any(|e| id_of(e).as_deref() == Some(OC_DEFAULT_MODEL))
                });
                if default_listed {
                    return None;
                }
                ps.0.iter().find_map(|(p, c)| {
                    let first = c.models.as_ref()?.first()?;
                    Some((p.trim().to_ascii_lowercase(), id_of(first)?))
                })
            })
            .unwrap_or_else(|| (OC_DEFAULT_PROVIDER.to_owned(), OC_DEFAULT_MODEL.to_owned()));
        OcModel {
            provider,
            model,
            pin: None,
            role: "default model",
        }
    }

    /// The fallbacks (`model-fallback-candidates.ts`
    /// `resolveFallbackCandidatesUncached`, `resolveConfiguredModelFallbacks`):
    /// the entry's own list when its model setting has one, else
    /// `agents.defaults.model.fallbacks`; each resolved like the primary
    /// (`resolveModelRefFromString`: the `@profile` is dropped, an alias
    /// resolves, a bare model is on the primary's provider).
    fn fallbacks(&self, primary: &OcModel) -> Vec<OcModel> {
        let list = oc_fallbacks_override(&self.entry.model).unwrap_or_else(|| {
            match self.defaults().and_then(|d| d.model.get()) {
                Some(OcModelSetting::Object(o)) => o.fallbacks.get().map(|a| oc_strings(a)),
                _ => None,
            }
            .unwrap_or_default()
        });
        list.iter()
            .filter_map(|raw| {
                let (without, _) = split_trailing_auth_profile(raw);
                let r = match self.alias(&without) {
                    Some(key) => oc_parse_ref(&key, &primary.provider),
                    None => oc_parse_ref(&without, &primary.provider),
                }?;
                Some(OcModel {
                    provider: r.0,
                    model: r.1,
                    pin: None,
                    role: "fallback model",
                })
            })
            .collect()
    }

    /// The runtime a model runs on (`model-runtime-policy.ts`
    /// `resolveModelRuntimePolicy`): an exact `agentRuntime` in the entry's
    /// then the defaults' `models`, then the provider's
    /// `models.providers.<p>.models[]` entry, then a `<provider>/*` entry,
    /// then `models.providers.<p>.agentRuntime`.
    fn runtime(&self, provider: &str, model: &str) -> Option<String> {
        let model_id = match model.split_once('/') {
            Some((p, m)) if p.trim().eq_ignore_ascii_case(provider) => m.trim(),
            _ => model.trim(),
        };
        let maps = self.model_maps();
        let scoped = |wildcard: bool| {
            for map in [maps[1], maps[0]].into_iter().flatten() {
                let mut matches: Vec<(String, &Lenient<OcModelOpts>)> = Vec::new();
                for (k, v) in map.iter() {
                    if oc_opts_runtime(v).is_none() {
                        continue;
                    }
                    let k = k.trim();
                    let parsed = k
                        .split_once('/')
                        .map(|(p, m)| (p.trim().to_ascii_lowercase(), m.trim()));
                    let hit = if wildcard {
                        parsed
                            .as_ref()
                            .is_some_and(|(p, m)| p == provider && *m == "*")
                    } else {
                        k == model_id
                            || parsed
                                .as_ref()
                                .is_some_and(|(p, m)| p == provider && *m == model_id)
                    };
                    if hit {
                        let p = parsed.map(|(p, _)| p).unwrap_or_default();
                        matches.push((p, v));
                    }
                }
                let own: Vec<&(String, &Lenient<OcModelOpts>)> =
                    matches.iter().filter(|(p, _)| p == provider).collect();
                let first = own.first().copied().or_else(|| matches.first());
                if let Some((_, v)) = first {
                    return oc_opts_runtime(v);
                }
            }
            None
        };
        if let Some(r) = scoped(false) {
            return Some(r);
        }
        let pc = self.provider_cfg(provider);
        if let Some(r) = pc
            .and_then(|c| c.models.as_ref())
            .and_then(|ms| {
                ms.iter()
                    .find(|e| e.id.get().is_some_and(|id| id.trim() == model_id))
            })
            .and_then(|e| oc_runtime_id(&e.agent_runtime))
        {
            return Some(r);
        }
        if let Some(r) = scoped(true) {
            return Some(r);
        }
        pc.and_then(|c| oc_runtime_id(&c.agent_runtime))
    }

    /// `resolveAgentDir`: the roster entry's `agentDir` (`~` expanded),
    /// else `<state>/agents/<id>/agent`.
    fn agent_dir(&self, agent_id: &str) -> PathBuf {
        let want = crate::lockdown::openclaw_agent_id(agent_id);
        let configured = oc_roster(self.agents())
            .unwrap_or_default()
            .into_iter()
            .find(|(k, _)| crate::lockdown::openclaw_agent_id(k) == want)
            .and_then(|(_, e)| e.agent_dir.text().map(str::to_owned));
        match configured {
            Some(p) => expand_home(&p, self.scope.home.as_deref()),
            None => self.scope.state_dir.join("agents").join(want).join("agent"),
        }
    }

    /// The agent whose store the others inherit in `legacy-main`, when the
    /// config names one (`legacy-inherited-auth-dir.ts`
    /// `resolveLegacyInheritedAuthAgentId`):
    /// `agents.defaults.authInheritance.agentId`, else the legacy default
    /// agent (one entry marked `default: true` unless `ownership` is
    /// `explicit`, else the sole entry). `None`: no inherited folder
    /// applies, and OpenClaw falls back to `main`
    /// ([`Self::shared_main_dirs`]).
    fn inherited_owner(&self) -> Option<String> {
        if let Some(id) = self
            .defaults()
            .and_then(|d| d.auth_inheritance.get())
            .and_then(|a| a.agent_id.text())
        {
            return Some(id.to_owned());
        }
        let roster = oc_roster(self.agents());
        let explicit = self
            .agents()
            .and_then(|a| a.ownership.get())
            .is_some_and(|o| o == "explicit");
        if let Some(r) = &roster {
            if !explicit {
                let marked: Vec<&String> = r
                    .iter()
                    .filter(|(_, e)| e.default.get() == Some(&true))
                    .map(|(k, _)| k)
                    .collect();
                if let [one] = marked.as_slice() {
                    return Some(crate::lockdown::openclaw_agent_id(one));
                }
            }
            if let [(one, _)] = r.as_slice() {
                return Some(crate::lockdown::openclaw_agent_id(one));
            }
        }
        None
    }

    /// The shared main folders when no inherited owner is configured, in
    /// merge order: `main`'s folder (`resolveAgentDir(cfg, "main")`, the
    /// `?? "main"` of `resolveLegacyInheritedAuthAgentId`), then
    /// `$OPENCLAW_AGENT_DIR` when set (`path-resolve.ts`
    /// `resolveSharedMainAuthAgentDir`, which `store.ts`
    /// `readRuntimeAuthProfileStoreFromSnapshots` reads through
    /// `resolveSharedAuthStorePath` when no `inheritedAuthDir` is passed).
    /// Both, not one for the other: the variable here is the connector's,
    /// and the gateway's own process may or may not have it (a limit
    /// this check states), so a login in either folder counts.
    fn shared_main_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.agent_dir("main")];
        if let Some(env) = &self.scope.agent_dir_env
            && !dirs.contains(env)
        {
            dirs.push(env.clone());
        }
        dirs
    }

    /// The merged store the shared agent's runs read (`runtime-snapshots`
    /// `loadRuntimeAuthProfileOwnerSnapshot`): the shared store under the
    /// agent's own, profile by profile. The shared store is the state
    /// database's (`<state>/state/openclaw.sqlite` `config_machine_state`
    /// `authProfiles.store` and `.state`) when `auth.sharedStore` there
    /// says `state-db`; otherwise (`legacy-main`, also when the row is
    /// missing) the inherited agent's folder ([`Self::inherited_owner`],
    /// passed by embedded runs as `inheritedAuthDir`), or with none
    /// configured the shared main folders ([`Self::shared_main_dirs`]). The
    /// marker decides first: `authInheritance` only picks the folder in
    /// `legacy-main` (`path-resolve.ts` `resolveSharedAuthStorePath`,
    /// `resolveLegacyInheritedAuthDir`).
    fn load_store(&mut self, d: &mut Detection) {
        if self.store.is_some() {
            return;
        }
        let state_db = self.scope.state_dir.join("state").join("openclaw.sqlite");
        let location = match db_open(&state_db) {
            Ok(None) => Ok(SharedStore::LegacyMain),
            Ok(Some(conn)) => shared_store_location(&conn).map_err(|e| (state_db.clone(), e)),
            Err(e) => Err((state_db.clone(), e)),
        };
        let own_dir = self.agent_dir(&self.scope.agent_id);
        let shared = match location {
            Err((path, why)) => {
                d.skip_file(&path, why);
                OcAuth::default()
            }
            Ok(SharedStore::StateDb) => {
                let cols = ("config_machine_state", "state_key", "value_json");
                db_store_pair(
                    &state_db,
                    (cols, "authProfiles.store"),
                    (cols, "authProfiles.state"),
                    d,
                )
            }
            Ok(SharedStore::LegacyMain) => {
                let owners = match self.inherited_owner() {
                    Some(id) => vec![self.agent_dir(&id)],
                    None => self.shared_main_dirs(),
                };
                // `$OPENCLAW_AGENT_DIR`'s folder over main's, profile by
                // profile, as OpenClaw reads it when the variable is set.
                let mut shared = OcAuth::default();
                for owner in owners.iter().filter(|o| **o != own_dir) {
                    shared = shared.merge(oc_agent_store(owner, d));
                }
                shared
            }
        };
        let own = oc_agent_store(&own_dir, d);
        self.store = Some(shared.merge(own));
    }

    /// Variable names OpenClaw's gateway loads from its `.env` files
    /// (`dotenv-global.ts` `resolveGlobalDotEnvFiles`: `<state dir>/.env`,
    /// `<config dir>/.env`, and `<home>/.config/openclaw/gateway.env`
    /// unless `$OPENCLAW_STATE_DIR` is set and the state directory is not
    /// `<home>/.openclaw`) and `openclaw.json` `env`, with where each is
    /// set.
    fn load_env(&mut self, d: &mut Detection) {
        if self.env.is_some() {
            return;
        }
        let mut files = vec![self.scope.state_dir.join(".env")];
        if let Some(dir) = self.scope.config_path.parent() {
            let f = dir.join(".env");
            if !files.contains(&f) {
                files.push(f);
            }
        }
        if let Some(h) = &self.scope.home
            && !(self.scope.state_dir_env_set && self.scope.state_dir != h.join(".openclaw"))
        {
            files.push(h.join(".config").join("openclaw").join("gateway.env"));
        }
        let mut out = BTreeMap::new();
        for f in files {
            if let Some((names, _)) = dotenv_scan(&f, &[], d) {
                for n in names {
                    out.entry(n).or_insert_with(|| shown_path(&f));
                }
            }
        }
        if let Some(e) = &self.cfg.env {
            for n in &e.0 {
                out.entry(n.clone())
                    .or_insert_with(|| format!("{} env", shown_path(&self.scope.config_path)));
            }
        }
        self.env = Some(out);
    }

    fn store(&self) -> &OcAuth {
        static EMPTY: std::sync::OnceLock<OcAuth> = std::sync::OnceLock::new();
        self.store
            .as_ref()
            .unwrap_or_else(|| EMPTY.get_or_init(OcAuth::default))
    }

    /// `resolveAuthProfileEligibility` (`auth-profiles/order.ts`): stored,
    /// for `provider` (auth IDs compared), matching its `auth.profiles`
    /// entry (provider, and `mode` equal to the type or `oauth` for a
    /// `token`), and usable.
    fn eligible(&self, provider: &str, pid: &str) -> Option<&OcProfile> {
        let p = self.store().profiles.get(pid)?;
        if oc_auth_provider(&p.provider) != provider {
            return None;
        }
        if let Some(c) = self
            .cfg
            .auth
            .get()
            .and_then(|a| a.profiles.get())
            .and_then(|ps| ps.get(pid))
        {
            // An entry that is not an object names no provider: never
            // this one.
            let c = c.get()?;
            let cp = c.provider.get().map_or("", String::as_str);
            if oc_auth_provider(cp) != provider {
                return None;
            }
            let mode = c.mode.get().map(String::as_str);
            if mode != p.kind.as_deref()
                && !(mode == Some("oauth") && p.kind.as_deref() == Some("token"))
            {
                return None;
            }
        }
        p.usable.then_some(p)
    }

    /// The profiles OpenClaw can use for `provider`, in no particular order
    /// (`resolveAuthProfileOrderWithMetadata`): the stored order for it,
    /// else `auth.order`, else the `auth.profiles` IDs for it, else every
    /// stored one for it; only the eligible ones. An order whose profiles
    /// are all missing from the store falls back to the stored ones when
    /// the order is the store's or `auth.profiles` names some; one whose
    /// profiles exist but none is eligible gives none. Also whether an
    /// explicit order was set.
    fn auth_order(&self, provider: &str) -> (Vec<String>, bool) {
        let key = oc_auth_provider(provider);
        let raw_key = provider.trim().to_ascii_lowercase();
        let find = |o: &BTreeMap<String, Vec<String>>, k: &str| {
            o.iter()
                .find(|(n, _)| n.trim().to_ascii_lowercase() == k)
                .map(|(_, v)| v.clone())
        };
        let auth = self.cfg.auth.get();
        let cfg_order: BTreeMap<String, Vec<String>> = auth
            .and_then(|a| a.order.get())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), oc_strings(v.get()?))))
                    .collect()
            })
            .unwrap_or_default();
        let store = self.store();
        let stored = find(&store.order, &key).or_else(|| find(&store.order, &raw_key));
        let from_store = stored.is_some();
        let explicit = stored
            .or_else(|| find(&cfg_order, &key))
            .or_else(|| find(&cfg_order, &raw_key));
        let cfg_profiles: Vec<String> = auth
            .and_then(|a| a.profiles.get())
            .map(|ps| {
                ps.iter()
                    .filter(|(_, v)| {
                        let p = v.get().and_then(|c| c.provider.get());
                        oc_auth_provider(p.map_or("", String::as_str)) == key
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        let store_profiles: Vec<String> = store
            .profiles
            .iter()
            .filter(|(_, p)| oc_auth_provider(&p.provider) == key)
            .map(|(k, _)| k.clone())
            .collect();
        let has_explicit = explicit.is_some();
        let base = explicit.unwrap_or_else(|| {
            if cfg_profiles.is_empty() {
                store_profiles.clone()
            } else {
                cfg_profiles.clone()
            }
        });
        let mut ids: Vec<String> = base
            .iter()
            .filter(|p| self.eligible(&key, p).is_some())
            .cloned()
            .collect();
        if ids.is_empty()
            && !base.is_empty()
            && base.iter().all(|p| !store.profiles.contains_key(p))
            && (from_store || !cfg_profiles.is_empty())
        {
            ids = store_profiles
                .iter()
                .filter(|p| self.eligible(&key, p).is_some())
                .cloned()
                .collect();
        }
        let mut seen = BTreeSet::new();
        ids.retain(|p| seen.insert(p.clone()));
        (ids, has_explicit)
    }

    /// The evidence for a profile: its file, never its ID.
    fn profile_file(&self, pid: &str) -> String {
        self.store()
            .sources
            .get(pid)
            .cloned()
            .unwrap_or_else(|| "the auth store".to_owned())
    }

    /// One model's logins, through the runtime it runs on.
    fn check_model(&mut self, m: &OcModel, d: &mut Detection) {
        if m.provider == super::openclaw::shared_config::PROXY_PROVIDER {
            return;
        }
        let runtime = match m.provider.as_str() {
            "claude-cli" => Some("claude-cli".to_owned()),
            "google-gemini-cli" => Some("google-gemini-cli".to_owned()),
            p => self.runtime(p, &m.model),
        };
        self.load_store(d);
        match runtime.as_deref() {
            Some("claude-cli") => self.check_claude_cli(m, d),
            Some("google-gemini-cli") => self.check_gemini_cli(m, d),
            Some("codex") => {
                d.skip(format!(
                    "{} {} runs on the codex runtime (the separate @openclaw/codex plugin), whose own login this connector can't read",
                    m.role,
                    m.shown()
                ));
                // `prepare-auth.ts`: the codex harness takes `openai` profiles.
                self.check_embedded(m, "openai", d);
            }
            _ => {
                let p = oc_auth_provider(&m.provider);
                self.check_embedded(m, &p, d);
            }
        }
    }

    /// The embedded runtime (`runtime-plan/prepare-auth.ts`
    /// `prepareAgentRuntimeAuth`, `model-auth-provider.ts`
    /// `resolveApiKeyForProviderCore`). A config key suppresses the
    /// profiles (`models.providers.<p>.apiKey` as a `SecretRef`, or a
    /// literal one with `auth: "api-key"`), unless the model pins a
    /// profile. Otherwise the pinned profile first, then every eligible
    /// profile in the order (OpenClaw rotates through them on cooldown and
    /// failover), then the provider's environment variable.
    fn check_embedded(&mut self, m: &OcModel, provider: &str, d: &mut Detection) {
        let pc = self.provider_cfg(provider);
        let auth_mode = pc.and_then(|c| c.auth.get()).cloned();
        let suppressed = m.pin.is_none()
            && pc.is_some_and(|c| {
                c.api_key == Secret::Ref
                    || (c.api_key == Secret::Literal && auth_mode.as_deref() == Some("api-key"))
            });
        if suppressed {
            return;
        }
        let (mut ids, _) = self.auth_order(provider);
        if let Some(pin) = &m.pin
            && self.eligible(provider, pin).is_some()
        {
            ids.retain(|p| p != pin);
            ids.insert(0, pin.clone());
        }
        for pid in &ids {
            let Some(p) = self.eligible(provider, pid) else {
                continue;
            };
            let Some(kind) = p.kind.clone() else {
                continue;
            };
            if let Some(sub) = oc_subscription(provider, &kind) {
                let shown = safe(provider);
                let which = if m.pin.as_deref() == Some(pid.as_str()) {
                    format!("the {shown} auth profile the model pins")
                } else {
                    format!("one of the {shown} auth profiles OpenClaw can use")
                };
                d.push(
                    sub,
                    provider,
                    format!(
                        "{} {}: {which} ({}) is type {}",
                        m.role,
                        m.shown(),
                        self.profile_file(pid),
                        safe(&kind)
                    ),
                );
                break;
            }
        }
        let names = oc_env_candidates(provider);
        if names.is_empty() {
            return;
        }
        d.limit(
            "the OpenClaw gateway's own process environment (ANTHROPIC_OAUTH_TOKEN, COPILOT_GITHUB_TOKEN, MINIMAX_OAUTH_TOKEN or CHUTES_OAUTH_TOKEN set outside OpenClaw's .env files and openclaw.json env)",
        );
        self.load_env(d);
        let env = self.env.as_ref().map(|e| {
            names
                .iter()
                .find_map(|n| e.get(*n).map(|w| ((*n).to_owned(), w.clone())))
        });
        if let Some(Some((name, place))) = env {
            let kind = match auth_mode.as_deref() {
                Some("oauth") => "oauth",
                Some("token") => "token",
                _ if name.contains("OAUTH_TOKEN") => "oauth",
                _ => "api_key",
            };
            if let Some(sub) = oc_subscription(provider, kind) {
                d.push(
                    sub,
                    provider,
                    format!("{} {}: {place} sets {name}", m.role, m.shown()),
                );
            }
        }
    }

    /// The `claude-cli` runtime (`cli-execution-auth.ts`
    /// `selectCliExecutionAuthProfile`, `cli-backend-auth-policy.ts`): a
    /// pinned profile if the model pins one (`anthropic:claude-cli` is
    /// Claude Code's own login), else the first `claude-cli` profile, or
    /// `anthropic` one that is not an API key, in the order; with none,
    /// Claude Code's own login on this computer.
    fn check_claude_cli(&self, m: &OcModel, d: &mut Detection) {
        const NATIVE: &str = "anthropic:claude-cli";
        let native = |d: &mut Detection| {
            d.push(
                SubscriptionProvider::AnthropicClaude,
                "anthropic",
                format!(
                    "{} {} runs on the claude-cli runtime, which uses Claude Code's own login",
                    m.role,
                    m.shown()
                ),
            );
        };
        let found = |pid: &str, p: &OcProfile, d: &mut Detection| {
            let kind = p.kind.as_deref().unwrap_or("");
            if kind != "api_key" {
                d.push(
                    SubscriptionProvider::AnthropicClaude,
                    "anthropic",
                    format!(
                        "{} {} runs on the claude-cli runtime with an anthropic auth profile ({}) of type {}",
                        m.role,
                        m.shown(),
                        self.profile_file(pid),
                        safe(kind)
                    ),
                );
            }
        };
        if let Some(pin) = &m.pin {
            if pin == NATIVE {
                native(d);
            } else if let Some(p) = self.store().profiles.get(pin)
                && (p.provider.trim() == "claude-cli"
                    || oc_auth_provider(&p.provider) == "anthropic")
            {
                found(pin, p, d);
            }
            return;
        }
        for provider in ["claude-cli", "anthropic"] {
            let (ids, explicit) = self.auth_order(provider);
            for pid in ids.iter().filter(|p| *p != NATIVE) {
                let Some(p) = self.store().profiles.get(pid) else {
                    continue;
                };
                let accepted = p.provider.trim() == "claude-cli"
                    || (oc_auth_provider(&p.provider) == "anthropic"
                        && p.kind.as_deref() != Some("api_key"));
                if accepted {
                    found(pid, p, d);
                    return;
                }
            }
            if explicit {
                break;
            }
        }
        native(d);
    }

    /// The `google-gemini-cli` runtime (`selectCliExecutionAuthProfile`):
    /// a `google-gemini-cli` profile of any type, or a `google` API key; a
    /// subscription when it is OAuth. With none, the Gemini CLI's own
    /// login, which this connector can't read: not checked.
    fn check_gemini_cli(&self, m: &OcModel, d: &mut Detection) {
        let accepted = |p: &OcProfile| {
            p.provider.trim() == "google-gemini-cli"
                || (oc_auth_provider(&p.provider) == "google"
                    && p.kind.as_deref() == Some("api_key"))
        };
        let found = |pid: &str, p: &OcProfile, d: &mut Detection| {
            if let Some(sub) = p
                .kind
                .as_deref()
                .and_then(|k| oc_subscription("google-gemini-cli", k))
            {
                d.push(
                    sub,
                    "google-gemini-cli",
                    format!(
                        "{} {} runs on the google-gemini-cli runtime with an auth profile ({}) of type {}",
                        m.role,
                        m.shown(),
                        self.profile_file(pid),
                        safe(p.kind.as_deref().unwrap_or(""))
                    ),
                );
            }
        };
        if let Some(pin) = &m.pin {
            if let Some(p) = self.store().profiles.get(pin)
                && accepted(p)
            {
                found(pin, p, d);
            }
            return;
        }
        let mut providers = vec!["google-gemini-cli"];
        if m.provider == "google" {
            providers.push("google");
        }
        for provider in providers {
            let (ids, explicit) = self.auth_order(provider);
            for pid in &ids {
                if let Some(p) = self.store().profiles.get(pid)
                    && accepted(p)
                {
                    found(pid, p, d);
                    return;
                }
            }
            if explicit {
                break;
            }
        }
        d.skip(format!(
            "{} {} runs on the google-gemini-cli runtime with the Gemini CLI's own login, which this connector can't read",
            m.role,
            m.shown()
        ));
    }
}

/// Where the shared auth store is (`auth.sharedStore`).
enum SharedStore {
    StateDb,
    LegacyMain,
}

/// `parseSharedAuthStoreOwnership`: no row is `legacy-main`; a row must be
/// exactly `{"location": "state-db" | "legacy-main"}` (OpenClaw refuses
/// anything else).
fn shared_store_location(conn: &rusqlite::Connection) -> Result<SharedStore, String> {
    use rusqlite::OptionalExtension as _;
    let v: Option<String> = conn
        .query_row(
            "SELECT value_json FROM config_machine_state WHERE state_key = 'auth.sharedStore'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| db_why(&e))?;
    let Some(v) = v else {
        return Ok(SharedStore::LegacyMain);
    };
    let parsed: Value = serde_json::from_str(&v)
        .map_err(|_| "auth.sharedStore is not the JSON OpenClaw writes".to_owned())?;
    match parsed.as_object() {
        Some(o) if o.len() == 1 => match o.get("location").and_then(Value::as_str) {
            Some("state-db") => Ok(SharedStore::StateDb),
            Some("legacy-main") => Ok(SharedStore::LegacyMain),
            _ => Err("auth.sharedStore names a location OpenClaw does not know".to_owned()),
        },
        _ => Err("auth.sharedStore names a location OpenClaw does not know".to_owned()),
    }
}

/// Why a SQLite call failed, for B (never data from the file).
fn db_why(e: &rusqlite::Error) -> String {
    use rusqlite::ErrorCode;
    match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            "busy: OpenClaw is writing it; a running connector checks again within a minute, and `connector doctor` checks it when run again".to_owned()
        }
        Some(ErrorCode::NotADatabase) => "not a SQLite database".to_owned(),
        _ => {
            let s = e.to_string();
            if s.contains("no such table") || s.contains("no such column") {
                "not an OpenClaw database this connector knows".to_owned()
            } else if s.contains("malformed JSON") || s.contains("JSON") {
                "holds JSON that is not what OpenClaw writes".to_owned()
            } else {
                "a SQLite error".to_owned()
            }
        }
    }
}

/// A Windows path without its verbatim prefix: `\\?\C:\x` is `C:\x`,
/// `\\?\UNC\server\share` is `\\server\share` (a `file:` URI can't
/// carry the `\\?\` form). Other text is unchanged.
fn strip_verbatim(s: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}").into()
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.into()
    } else {
        s.into()
    }
}

/// A SQLite path as a `file:` URI with `immutable=1`, or `None` when the
/// path is not UTF-8. On Windows the verbatim prefix is dropped
/// ([`strip_verbatim`]) and `\` is `/`.
fn sqlite_immutable_uri(path: &Path) -> Option<String> {
    use std::fmt::Write as _;
    let s = path.to_str()?;
    let s = if cfg!(windows) {
        strip_verbatim(s).replace('\\', "/")
    } else {
        s.to_owned()
    };
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out.push_str("?immutable=1");
    Some(out)
}

/// Open a SQLite file read-only; `Ok(None)` when it is missing. A database
/// in WAL mode with no `-wal` content is opened `immutable=1`, which takes
/// no locks and creates no `-wal` or `-shm` file (a plain read-only open
/// of a WAL database creates both). One in rollback-journal mode, or with
/// a `-wal` to read, is opened read-only with locks, so a busy one says
/// so instead of being read half-written. When the immutable open or a
/// first read through it fails (a URI this SQLite build or path can't
/// take), the file is opened the plain read-only way instead, so it is
/// still checked.
// OpenClaw's own database: another program's, not a connector store, so
// not `crate::sqlite_open`'s (#1337).
#[allow(clippy::disallowed_methods)]
fn db_open(path: &Path) -> Result<Option<rusqlite::Connection>, String> {
    use rusqlite::{Connection, OpenFlags};
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(m) if !m.is_file() => return Err("not a file".to_owned()),
        Ok(_) => {}
    }
    let mut header = [0_u8; 100];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut header))
        .map_err(|e| e.to_string())?;
    if n < 100 || &header[..16] != b"SQLite format 3\0" {
        return Err("not a SQLite database".to_owned());
    }
    let wal_mode = header[18] == 2 && header[19] == 2;
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let wal_has_content = std::fs::metadata(PathBuf::from(wal)).is_ok_and(|m| m.len() > 0);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let immutable = sqlite_immutable_uri(path)
        .filter(|_| wal_mode && !wal_has_content)
        .and_then(|uri| {
            let c = Connection::open_with_flags(uri, flags | OpenFlags::SQLITE_OPEN_URI).ok()?;
            c.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .ok()?;
            Some(c)
        });
    let conn = match immutable {
        Some(c) => c,
        None => Connection::open_with_flags(path, flags).map_err(|e| db_why(&e))?,
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
    Ok(Some(conn))
}

/// The SQL for one profile's facts, from `json_each(...) p`: provider,
/// type, a yes or no for each secret field, and the expiry. The secret
/// values stay inside SQLite.
fn profile_sql(table: &str, key_col: &str, val_col: &str) -> String {
    let text = |f: &str| {
        format!(
            "CASE WHEN json_type(p.value, '$.{f}') = 'text' THEN json_extract(p.value, '$.{f}') END"
        )
    };
    let lit = |f: &str| {
        format!(
            "coalesce(json_type(p.value, '$.{f}') = 'text' AND length(trim(json_extract(p.value, '$.{f}'))) > 0, 0)"
        )
    };
    let any = |f: &str| format!("coalesce(json_type(p.value, '$.{f}') IN ('object', 'text'), 0)");
    format!(
        "SELECT p.key, {}, coalesce({}, {}), {}, {}, {}, {}, {}, {}, json_type(p.value, '$.expires'), \
         CASE WHEN json_type(p.value, '$.expires') IN ('integer', 'real') THEN json_extract(p.value, '$.expires') END \
         FROM {table} s, json_each(s.{val_col}, '$.profiles') p WHERE s.{key_col} = ?1",
        text("provider"),
        text("type"),
        text("mode"),
        lit("key"),
        any("keyRef"),
        lit("token"),
        any("tokenRef"),
        lit("access"),
        lit("refresh"),
    )
}

type Profiles = BTreeMap<String, OcProfile>;
type Order = BTreeMap<String, Vec<String>>;

/// The profiles (when `profiles`) and order in row `key` of `table`.
/// `Ok(None)` when there is no such row.
fn db_read(
    conn: &rusqlite::Connection,
    (table, key_col, val_col): (&str, &str, &str),
    key: &str,
    profiles: bool,
) -> Result<Option<(Profiles, Order)>, String> {
    use rusqlite::OptionalExtension as _;
    let head: Option<(i64, Option<String>, Option<String>)> = conn
        .query_row(
            &format!(
                "SELECT json_valid({val_col}), CASE WHEN json_valid({val_col}) THEN json_type({val_col}, '$.profiles') END, CASE WHEN json_valid({val_col}) THEN json_type({val_col}, '$.order') END FROM {table} WHERE {key_col} = ?1"
            ),
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| db_why(&e))?;
    let Some((valid, ptype, otype)) = head else {
        return Ok(None);
    };
    let malformed = || format!("its {table} row {key} is not the JSON OpenClaw writes");
    if valid == 0
        || ptype.as_deref().is_some_and(|t| t != "object")
        || otype.as_deref().is_some_and(|t| t != "object")
    {
        return Err(malformed());
    }
    let mut out_profiles = BTreeMap::new();
    if profiles {
        let mut stmt = conn
            .prepare(&profile_sql(table, key_col, val_col))
            .map_err(|e| db_why(&e))?;
        let rows = stmt
            .query_map([key], |r| {
                let expires = match r.get::<_, Option<String>>(9)?.as_deref() {
                    None | Some("null") => Expires::Missing,
                    Some("integer" | "real") => r
                        .get::<_, Option<f64>>(10)?
                        .map_or(Expires::Invalid, Expires::At),
                    Some(_) => Expires::Invalid,
                };
                Ok((
                    r.get::<_, String>(0)?,
                    OcProfile::new(
                        r.get(1)?,
                        r.get(2)?,
                        OcSecrets {
                            key: r.get(3)?,
                            key_ref: r.get(4)?,
                            token: r.get(5)?,
                            token_ref: r.get(6)?,
                            access: r.get(7)?,
                            refresh: r.get(8)?,
                            expires,
                        },
                    ),
                ))
            })
            .map_err(|e| db_why(&e))?;
        for row in rows {
            let (k, p) = row.map_err(|e| db_why(&e))?;
            out_profiles.insert(k, p);
        }
    }
    let mut order = BTreeMap::new();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT o.key, o.value, o.type FROM {table} s, json_each(s.{val_col}, '$.order') o WHERE s.{key_col} = ?1"
        ))
        .map_err(|e| db_why(&e))?;
    let rows = stmt
        .query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| db_why(&e))?;
    for row in rows {
        let (provider, ids, kind) = row.map_err(|e| db_why(&e))?;
        if kind != "array" {
            return Err(malformed());
        }
        let ids: Vec<String> =
            serde_json::from_str(ids.as_deref().unwrap_or("[]")).map_err(|_| malformed())?;
        order.insert(provider, ids);
    }
    Ok(Some((out_profiles, order)))
}

/// A store and its state row (the state's order wins).
fn db_store_pair(
    path: &Path,
    (store_cols, store_key): ((&str, &str, &str), &str),
    (state_cols, state_key): ((&str, &str, &str), &str),
    d: &mut Detection,
) -> OcAuth {
    let conn = match db_open(path) {
        Ok(Some(c)) => c,
        Ok(None) => return OcAuth::default(),
        Err(e) => {
            d.skip_file(path, e);
            return OcAuth::default();
        }
    };
    let store = match db_read(&conn, store_cols, store_key, true) {
        Ok(s) => s.unwrap_or_default(),
        Err(e) => {
            d.skip_file(path, e);
            return OcAuth::default();
        }
    };
    let state = match db_read(&conn, state_cols, state_key, false) {
        Ok(s) => s.map(|(_, o)| o).unwrap_or_default(),
        Err(e) => {
            d.skip_file(path, e);
            BTreeMap::new()
        }
    };
    let (profiles, mut order) = store;
    order.extend(state);
    OcAuth::from(profiles, order, path)
}

/// An agent's own store: `<agentDir>/openclaw-agent.sqlite`
/// (`auth_profile_store` and `auth_profile_state`, row `primary`), else
/// the legacy `<agentDir>/auth-profiles.json`.
fn oc_agent_store(agent_dir: &Path, d: &mut Detection) -> OcAuth {
    let db = agent_dir.join("openclaw-agent.sqlite");
    if db.exists() {
        return db_store_pair(
            &db,
            (("auth_profile_store", "store_key", "store_json"), "primary"),
            (("auth_profile_state", "state_key", "state_json"), "primary"),
            d,
        );
    }
    let legacy = agent_dir.join("auth-profiles.json");
    match read_json::<OcStoreFile>(&legacy, "OpenClaw", d) {
        None => OcAuth::default(),
        Some(s) => {
            let profiles = s
                .profiles
                .into_iter()
                .map(|(k, p)| (k, OcProfile::from(p)))
                .collect();
            OcAuth::from(profiles, s.order, &legacy)
        }
    }
}

/// The subscription logins the shared OpenClaw agent's turns can use.
///
/// - The models: the primary ([`Oc::primary`]: the entry's model, else
///   `agents.defaults.model`, aliases and OpenClaw's implicit default
///   resolved; a trailing `@<profile>` pins the session's first profile,
///   [`split_trailing_auth_profile`]) and every fallback
///   ([`Oc::fallbacks`]). The Mode 2 proxy provider is never a
///   subscription.
/// - Each model's runtime ([`Oc::runtime`]): `claude-cli` uses an
///   Anthropic OAuth or token profile or Claude Code's own login;
///   `google-gemini-cli` a Gemini CLI profile or the CLI's own login (not
///   checked); `codex` its own login (not checked) or `openai` profiles;
///   anything else the embedded runtime's profiles, config key and
///   environment ([`Oc::check_embedded`]).
/// - The stores ([`Oc::load_store`]), with eligibility and order as
///   OpenClaw 2026.11.3 resolves them ([`Oc::auth_order`]).
/// - A subscription: a profile of `type` `oauth`, or `token` for
///   `anthropic` (a `claude setup-token`), any `github-copilot`
///   credential, or an `*_OAUTH_TOKEN` / `COPILOT_GITHUB_TOKEN` variable
///   in OpenClaw's `.env` files or `openclaw.json` `env`.
#[must_use]
pub fn detect_openclaw(scope: &OpenClawScope) -> Detection {
    let mut d = Detection::default();
    let Some(mut text) = read_small(&scope.config_path, &mut d) else {
        if !scope.config_path.exists() {
            d.skip(format!("{} is missing", shown_path(&scope.config_path)));
        }
        return d;
    };
    let parsed = json5::from_str::<OcConfig>(&text);
    text.zeroize();
    let Ok(cfg) = parsed else {
        d.skip_file(&scope.config_path, "not the JSON5 OpenClaw reads");
        return d;
    };
    let want = crate::lockdown::openclaw_agent_id(&scope.agent_id);
    let entry = oc_roster(cfg.agents.get())
        .unwrap_or_default()
        .into_iter()
        .find(|(k, _)| crate::lockdown::openclaw_agent_id(k) == want)
        .map_or_else(OcAgentEntry::default, |(_, e)| e.clone());
    let mut oc = Oc {
        scope,
        cfg,
        entry,
        store: None,
        env: None,
    };
    let primary = oc.primary();
    let fallbacks = oc.fallbacks(&primary);
    oc.check_model(&primary, &mut d);
    for f in fallbacks {
        oc.check_model(&f, &mut d);
    }
    d
}

/// What kind of login the shared OpenClaw agent's model is paid with (C85,
/// #1761), as [`openclaw_login_kind`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginKind {
    /// A personal subscription ([`detect_openclaw`] found one anywhere in
    /// the chain): C44's warning, never C85's line.
    Subscription,
    /// The owner's own API key for a provider other than OpenRouter.
    ApiKey,
    /// The owner's own OpenRouter key (`openclaw onboard --auth-choice
    /// openrouter-api-key`, the shapes C84 accepts).
    OpenrouterKey,
    /// Not found for certain: no login, a login of another kind, a model
    /// on a runtime with its own login, the Mode 2 proxy, or something
    /// that could not be read. "No subscription found" is this, never an
    /// API key.
    NotKnown,
}

impl LoginKind {
    /// An API key of the owner's own was found for certain (C85).
    #[must_use]
    pub fn is_owner_api_key(self) -> bool {
        matches!(self, Self::ApiKey | Self::OpenrouterKey)
    }
}

/// What kind of login the shared OpenClaw agent's primary model starts on,
/// read-only, by the same reading as [`detect_openclaw`] (nothing in
/// OpenClaw's settings or stores is changed, and no key is read: a
/// profile's `type` and whether its key field is set, nothing more).
///
/// - [`LoginKind::Subscription`] when [`detect_openclaw`] finds a personal
///   subscription anywhere (the primary or a fallback): one warning at
///   most, and C44's comes first.
/// - Otherwise [`LoginKind::NotKnown`] when anything could not be checked
///   (a "not checked" reason), or when the primary model is the Mode 2
///   proxy, runs on a runtime with a login of its own (`claude-cli`,
///   `google-gemini-cli`, `codex`), or takes its key from the provider's
///   config or the environment (outside the shapes C84 accepts).
/// - Otherwise the first eligible auth profile OpenClaw tries for the
///   primary model (the pinned one, else the first in the order:
///   `auth.order` or the store's, `auth.profiles`, the stored ones;
///   [`Oc::auth_order`]): an `api_key` profile is
///   [`LoginKind::OpenrouterKey`] for `openrouter`, else
///   [`LoginKind::ApiKey`]; any other kind, or none, is
///   [`LoginKind::NotKnown`].
#[must_use]
pub fn openclaw_login_kind(scope: &OpenClawScope) -> LoginKind {
    let d = detect_openclaw(scope);
    if !d.logins.is_empty() {
        return LoginKind::Subscription;
    }
    if !d.not_checked.is_empty() {
        return LoginKind::NotKnown;
    }
    owner_api_key(scope).unwrap_or(LoginKind::NotKnown)
}

/// The primary model's first login when it is an API key profile
/// ([`openclaw_login_kind`]); `None` otherwise. Its own reading of the
/// config and stores, so a "not checked" reason here is `None` too.
fn owner_api_key(scope: &OpenClawScope) -> Option<LoginKind> {
    let mut d = Detection::default();
    let mut text = read_small(&scope.config_path, &mut d)?;
    let parsed = json5::from_str::<OcConfig>(&text);
    text.zeroize();
    let cfg = parsed.ok()?;
    let want = crate::lockdown::openclaw_agent_id(&scope.agent_id);
    let entry = oc_roster(cfg.agents.get())
        .unwrap_or_default()
        .into_iter()
        .find(|(k, _)| crate::lockdown::openclaw_agent_id(k) == want)
        .map_or_else(OcAgentEntry::default, |(_, e)| e.clone());
    let mut oc = Oc {
        scope,
        cfg,
        entry,
        store: None,
        env: None,
    };
    let m = oc.primary();
    if m.provider == super::openclaw::shared_config::PROXY_PROVIDER {
        return None;
    }
    // A runtime with its own login: not the embedded one's profiles.
    if matches!(m.provider.as_str(), "claude-cli" | "google-gemini-cli") {
        return None;
    }
    if matches!(
        oc.runtime(&m.provider, &m.model).as_deref(),
        Some("claude-cli" | "google-gemini-cli" | "codex")
    ) {
        return None;
    }
    let provider = oc_auth_provider(&m.provider);
    // A key in `models.providers.<p>` suppresses the profiles: not a shape
    // C84 accepts, so not "for certain".
    if oc.provider_cfg(&provider).is_some_and(|c| c.api_key.any()) {
        return None;
    }
    oc.load_store(&mut d);
    if !d.not_checked.is_empty() {
        return None;
    }
    let (mut ids, _) = oc.auth_order(&provider);
    if let Some(pin) = &m.pin {
        oc.eligible(&provider, pin)?;
        ids.retain(|p| p != pin);
        ids.insert(0, pin.clone());
    }
    let first = oc.eligible(&provider, ids.first()?)?;
    (first.kind.as_deref() == Some("api_key")).then_some(if provider == "openrouter" {
        LoginKind::OpenrouterKey
    } else {
        LoginKind::ApiKey
    })
}

/// [`openclaw_login_kind`]'s tests, in their own file.
#[cfg(test)]
mod login_kind_tests;

mod no_account;
pub use no_account::openclaw_has_no_account;
#[cfg(test)]
mod no_account_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use SubscriptionProvider as P;

    /// A fake secret in every fixture: it must never show up in what the
    /// detectors say.
    const SECRET: &str = "sk-SECRETVALUE-0123456789";

    /// No login found (not-checked reasons allowed).
    fn assert_none(d: &Detection) {
        assert_eq!(d.providers(), Vec::<P>::new(), "{d:?}");
    }

    fn assert_no_secret(d: &Detection) {
        for l in log_lines(d) {
            assert!(!l.contains("SECRETVALUE"), "{l}");
            assert!(!l.contains("example.com"), "{l}");
        }
    }

    // ------------------------------------------------------------ Hermes

    fn hermes_home(config: &str, env: Option<&str>, auth: Option<&str>) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("config.yaml"), config).unwrap();
        if let Some(e) = env {
            std::fs::write(d.path().join(".env"), e).unwrap();
        }
        if let Some(a) = auth {
            std::fs::write(d.path().join("auth.json"), a).unwrap();
        }
        d
    }

    fn hermes(config: &str, env: Option<&str>, auth: Option<&str>) -> Detection {
        let h = hermes_home(config, env, auth);
        let d = detect_hermes(h.path());
        assert_no_secret(&d);
        d
    }

    fn provider_yaml(p: &str) -> String {
        format!("model:\n  provider: \"{p}\"\n  default: \"some-model\"\n")
    }

    #[test]
    fn hermes_oauth_only_providers_warn() {
        let codex_auth = format!(
            r#"{{"version":1,"active_provider":"openai-codex","providers":{{"openai-codex":{{"tokens":{{"access_token":"{SECRET}","refresh_token":"{SECRET}"}},"auth_mode":"chatgpt"}}}},
            "credential_pool":{{"openai-codex":[{{"id":"a1","auth_type":"oauth","source":"device_code","access_token":"{SECRET}"}}]}}}}"#
        );
        for (p, want) in [
            ("openai-codex", P::OpenaiCodex),
            ("chatgpt", P::OpenaiCodex),
            ("xai-oauth", P::XaiGrok),
            ("qwen-oauth", P::QwenPortal),
            ("qwen-portal", P::QwenPortal),
            ("minimax-oauth", P::MinimaxPortal),
            ("copilot", P::GithubCopilot),
            ("solstice", P::GoogleGemini),
        ] {
            let d = hermes(&provider_yaml(p), None, Some(&codex_auth));
            assert_eq!(d.providers(), [want], "{p}: {d:?}");
            assert!(d.not_checked.is_empty(), "{d:?}");
        }
        // `auto`: the logged-in provider from auth.json.
        let d = hermes(&provider_yaml("auto"), None, Some(&codex_auth));
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(d.logins[0].evidence.contains("active_provider"), "{d:?}");
        // `.env`'s provider when config.yaml names none.
        let d = hermes(
            "model:\n  default: \"m\"\n",
            Some("HERMES_INFERENCE_PROVIDER=openai-codex\n"),
            None,
        );
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
    }

    /// M5: the aliases come from Hermes's own tables (`_PROVIDER_ALIASES`,
    /// the plugin profiles' `aliases`, Copilot's IDs).
    #[test]
    fn hermes_aliases_follow_its_alias_tables() {
        for (alias, want) in [
            ("codex", P::OpenaiCodex),
            ("openai_codex", P::OpenaiCodex),
            ("CHATGPT", P::OpenaiCodex),
            ("claude-oauth", P::AnthropicClaude),
            ("nous-portal", P::NousPortal),
            ("nousresearch", P::NousPortal),
            ("qwen", P::QwenPortal),
            ("qwen-cli", P::QwenPortal),
            ("minimax-oauth-io", P::MinimaxPortal),
            ("minimax_oauth", P::MinimaxPortal),
            ("grok-oauth", P::XaiGrok),
            ("solstice-oauth", P::GoogleGemini),
            ("github-copilot", P::GithubCopilot),
            ("copilot-acp-agent", P::GithubCopilot),
        ] {
            let d = hermes(&provider_yaml(alias), None, None);
            assert_eq!(d.providers(), [want], "{alias}: {d:?}");
        }
        // Built-in entries win over plugin ones, and plain API-key aliases
        // stay API keys.
        assert_eq!(hermes_canonical("grok"), "xai");
        assert_eq!(hermes_canonical(" Google "), "gemini");
        assert_eq!(hermes_canonical("unknown-thing"), "unknown-thing");
        for alias in ["grok", "x-ai", "google", "or", "dashscope"] {
            assert_none(&hermes(&provider_yaml(alias), None, None));
        }
        // Every alias appears once (a Python dict keeps the last).
        let mut seen = BTreeSet::new();
        for (a, _) in HERMES_ALIASES {
            assert!(seen.insert(*a), "{a} twice");
        }
    }

    #[test]
    fn hermes_nous_warns_unless_anonymous() {
        let signed = format!(
            r#"{{"providers":{{"nous":{{"access_token":"{SECRET}","auth_method":"oauth_device_code"}}}}}}"#
        );
        let d = hermes(&provider_yaml("nous"), None, Some(&signed));
        assert_eq!(d.providers(), [P::NousPortal], "{d:?}");
        let anon = format!(
            r#"{{"providers":{{"nous":{{"access_token":"{SECRET}","auth_method":"anonymous"}}}}}}"#
        );
        assert_none(&hermes(&provider_yaml("nous"), None, Some(&anon)));
    }

    #[test]
    fn hermes_anthropic_warns_on_any_live_oauth_row() {
        let pool = |rows: &str| format!(r#"{{"credential_pool":{{"anthropic":[{rows}]}}}}"#);
        let oauth = format!(
            r#"{{"id":"o","auth_type":"oauth","source":"claude_code","priority":0,"access_token":"{SECRET}"}}"#
        );
        let key = format!(
            r#"{{"id":"k","auth_type":"api_key","source":"env:ANTHROPIC_API_KEY","priority":-1,"access_token":"{SECRET}"}}"#
        );
        let cfg = provider_yaml("anthropic");
        // H1: [key, oauth], the key first: the pool can still rotate to
        // the OAuth row.
        for rows in [format!("{key},{oauth}"), format!("{oauth},{key}")] {
            let d = hermes(&cfg, None, Some(&pool(&rows)));
            assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
            assert!(
                d.logins[0]
                    .evidence
                    .contains("has a live auth_type oauth row (source claude_code)"),
                "{d:?}"
            );
            assert!(d.logins[0].message().contains("can use"), "{d:?}");
        }
        // Keys only: none.
        assert_none(&hermes(&cfg, None, Some(&pool(&key))));
        // A dead OAuth row is not live.
        let dead = oauth.replace("\"priority\":0", "\"priority\":0,\"last_status\":\"dead\"");
        assert_none(&hermes(&cfg, None, Some(&pool(&format!("{dead},{key}")))));
        // An exhausted one comes back after its cooldown: it counts.
        let tired = oauth.replace(
            "\"priority\":0",
            "\"priority\":0,\"last_status\":\"exhausted\"",
        );
        let d = hermes(&cfg, None, Some(&pool(&format!("{key},{tired}"))));
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        // The source is printed restricted to [A-Za-z0-9._/:-].
        let odd = oauth.replace("claude_code", "x y<b>\\u001b[31m");
        let d = hermes(&cfg, None, Some(&pool(&odd)));
        let e = &d.logins[0].evidence;
        assert!(e.contains("(source x?y?b???31m)"), "{e}");
        // No pool: the .env names.
        let d = hermes(&cfg, Some(&format!("ANTHROPIC_TOKEN={SECRET}\n")), None);
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        let d = hermes(
            &cfg,
            Some(&format!(
                "CLAUDE_CODE_OAUTH_TOKEN=\"{SECRET}\"\nANTHROPIC_API_KEY={SECRET}\n"
            )),
            None,
        );
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        assert_none(&hermes(
            &cfg,
            Some(&format!("export ANTHROPIC_API_KEY={SECRET}\n")),
            None,
        ));
        // An empty variable is not a key: only Claude logins are left.
        let d = hermes(&cfg, Some("ANTHROPIC_API_KEY=\n"), None);
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        let d = hermes("model:\n  provider: claude-code\n", None, None);
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
    }

    #[test]
    fn hermes_api_key_providers_do_not_warn() {
        for (cfg, env) in [
            (
                provider_yaml("openrouter"),
                format!("OPENROUTER_API_KEY={SECRET}\n"),
            ),
            (
                format!(
                    "model:\n  provider: \"custom\"\n  base_url: \"http://127.0.0.1:9/v1\"\n  api_key: \"{SECRET}\"\n"
                ),
                String::new(),
            ),
            (
                provider_yaml("gemini"),
                format!("GEMINI_API_KEY={SECRET}\n"),
            ),
        ] {
            let d = hermes(&cfg, Some(&env), None);
            assert_eq!(d, Detection::default(), "{cfg}");
        }
    }

    /// N1: every fallback entry (`fallback_providers`, then the legacy
    /// `fallback_model`, a mapping or a list) goes through the same check
    /// as the primary.
    #[test]
    fn hermes_checks_every_fallback_entry() {
        let primary = "model:\n  provider: openrouter\n  default: x\n";
        // A list: the second entry is a Codex login.
        let d = hermes(
            &format!(
                "{primary}fallback_providers:\n  - provider: gemini\n    model: g\n  - provider: Codex\n    model: gpt-5.5\n"
            ),
            Some(&format!("OPENROUTER_API_KEY={SECRET}\n")),
            None,
        );
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0]
                .evidence
                .starts_with("config.yaml fallback_providers[1] provider: openai-codex"),
            "{d:?}"
        );
        // The legacy single mapping.
        let d = hermes(
            &format!("{primary}fallback_model:\n  provider: nous\n  model: hermes-4\n"),
            None,
            None,
        );
        assert_eq!(d.providers(), [P::NousPortal], "{d:?}");
        assert!(
            d.logins[0]
                .evidence
                .starts_with("config.yaml fallback_model provider: nous"),
            "{d:?}"
        );
        // Both keys, and a primary that is a subscription too: each found.
        let d = hermes(
            "model:\n  provider: copilot\nfallback_providers: [{provider: qwen, model: q}]\nfallback_model: [{provider: xai-oauth, model: grok}]\n",
            None,
            None,
        );
        assert_eq!(
            d.providers(),
            [P::GithubCopilot, P::QwenPortal, P::XaiGrok],
            "{d:?}"
        );
        // Entries Hermes skips: no model, no provider, not a mapping,
        // `auto` (resolves like the primary).
        let d = hermes(
            &format!(
                "{primary}fallback_providers:\n  - provider: openai-codex\n  - model: m\n  - openai-codex\n  - provider: auto\n    model: m\nfallback_model: openai-codex\n"
            ),
            None,
            None,
        );
        assert_eq!(d, Detection::default(), "{d:?}");
    }

    /// An Anthropic fallback: the entry's own key is used as given (an API
    /// key, or a Claude setup-token); without one, the home's credentials
    /// decide, as for the primary.
    #[test]
    fn hermes_anthropic_fallback_keys() {
        let primary = "model:\n  provider: openrouter\n  default: x\n";
        let anthropic = |entry: &str| {
            format!(
                "{primary}fallback_providers:\n  - provider: claude\n    model: sonnet\n{entry}"
            )
        };
        for (entry, env, want) in [
            (
                format!("    api_key: \"{SECRET}\"\n"),
                String::new(),
                vec![],
            ),
            // An inline setup-token is a Claude login, whatever else is set.
            (
                format!("    api_key: \" sk-ant-oat01-{SECRET}\"\n"),
                format!("ANTHROPIC_API_KEY={SECRET}\n"),
                vec![P::AnthropicClaude],
            ),
            // A Console key that only contains the prefix later: an API key.
            (
                format!("    api_key: \"sk-ant-api03-sk-ant-oat-{SECRET}\"\n"),
                String::new(),
                vec![],
            ),
            (
                "    key_env: MY_ANTHROPIC\n".to_owned(),
                format!("MY_ANTHROPIC={SECRET}\n"),
                vec![],
            ),
            (
                "    api_key_env: MY_ANTHROPIC\n".to_owned(),
                format!("MY_ANTHROPIC={SECRET}\n"),
                vec![],
            ),
            // The variable it names is not set: Hermes's own resolution.
            (
                "    key_env: MY_ANTHROPIC\n".to_owned(),
                String::new(),
                vec![P::AnthropicClaude],
            ),
            (
                String::new(),
                format!("ANTHROPIC_API_KEY={SECRET}\n"),
                vec![],
            ),
            (
                String::new(),
                format!("CLAUDE_CODE_OAUTH_TOKEN={SECRET}\n"),
                vec![P::AnthropicClaude],
            ),
        ] {
            let d = hermes(&anthropic(&entry), Some(&env), None);
            assert_eq!(d.providers(), want, "{entry} {env}: {d:?}");
            if entry.contains("sk-ant-oat01") {
                assert_eq!(
                    d.logins[0].evidence,
                    "config.yaml fallback_providers[0] provider: anthropic; its inline api_key is a Claude setup-token (sk-ant-oat)"
                );
            }
        }
    }

    /// The YAML tree is reduced and zeroed; the view keeps only the
    /// provider, where each entry is, and whether it has a key.
    #[test]
    fn hermes_config_view_keeps_only_what_the_check_needs() {
        let docs = yaml_rust2::YamlLoader::load_from_str(&format!(
            "model:\n  provider: anthropic\n  api_key: \"{SECRET}\"\nfallback_providers:\n  - provider: openai-codex\n    model: 5\n    api_key: \"{SECRET}\"\n    key_env: \"bad name\"\n  - provider: x\n    model: false\n"
        ))
        .unwrap();
        let v = HermesConfig::from_yaml(&docs[0]);
        zero_yaml(docs);
        assert_eq!(v.provider.as_deref(), Some("anthropic"));
        assert_eq!(v.fallbacks.len(), 1);
        let f = &v.fallbacks[0];
        assert_eq!(
            (
                f.provider.as_str(),
                f.at.as_str(),
                f.api_key,
                f.api_key_oauth,
                &f.key_env
            ),
            (
                "openai-codex",
                "config.yaml fallback_providers[0]",
                true,
                false,
                &None
            )
        );
        // An inline key's facts, read where it lies.
        let facts = |y: &str| {
            let docs = yaml_rust2::YamlLoader::load_from_str(&format!("k: {y}")).unwrap();
            let f = py_key_facts(&docs[0]["k"]);
            zero_yaml(docs);
            f
        };
        assert_eq!(facts(&format!("\" sk-ant-oat01-{SECRET} \"")), (true, true));
        assert_eq!(facts(&format!("\"sk-ant-api03-{SECRET}\"")), (true, false));
        assert_eq!(facts("\"  \""), (false, false));
        assert_eq!(facts("0"), (false, false));
        assert_eq!(facts("7"), (true, false));
        assert_eq!(facts("0.0"), (false, false));
        assert_eq!(facts("true"), (true, false));
        assert_eq!(facts("false"), (false, false));
        assert_eq!(facts("~"), (false, false));
        assert_eq!(facts("[1]"), (false, false));
        // A deep tree is zeroed without recursion.
        let deep = format!("{}x{}", "[".repeat(200), "]".repeat(200));
        if let Ok(docs) = yaml_rust2::YamlLoader::load_from_str(&deep) {
            zero_yaml(docs);
        }
    }

    #[test]
    fn dotenv_keeps_only_variable_names() {
        assert!(is_env_name("ANTHROPIC_API_KEY") && is_env_name("_x1"));
        for bad in ["", "1A", "A-B", "a b", "sk-SECRETVALUE", "A.B", "é"] {
            assert!(!is_env_name(bad), "{bad}");
        }
        let h = tempfile::tempdir().unwrap();
        let p = h.path().join(".env");
        std::fs::write(
            &p,
            format!("GOOD=1\n{SECRET}=x\nexport ALSO_GOOD=\"y\"\nsk SECRET=z\n# C=1\nEMPTY=\n"),
        )
        .unwrap();
        let (names, _) = dotenv_scan(&p, &[], &mut Detection::default()).unwrap();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["ALSO_GOOD", "GOOD"]);
    }

    /// M4: what can't be read is not checked, with why, never a pass.
    #[test]
    fn hermes_unreadable_files_are_not_checked() {
        let d = hermes("model: [unclosed\n", None, None);
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        assert!(
            d.not_checked[0].contains("config.yaml") && d.not_checked[0].contains("not YAML"),
            "{d:?}"
        );
        // A broken auth.json: not checked, and the provider still decides.
        let d = hermes(
            &provider_yaml("openrouter"),
            None,
            Some(&format!("{{\"credential_pool\": {{\"x\": \"{SECRET}")),
        );
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        assert!(d.not_checked[0].contains("auth.json"), "{d:?}");
        // Wrong shapes (a list where a map is) are malformed too.
        let d = hermes(
            &provider_yaml("anthropic"),
            Some(&format!("ANTHROPIC_API_KEY={SECRET}\n")),
            Some(r#"{"credential_pool":{"anthropic":"oops"}}"#),
        );
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        // config.yaml as a directory, or missing.
        let h = tempfile::tempdir().unwrap();
        std::fs::create_dir(h.path().join("config.yaml")).unwrap();
        let d = detect_hermes(h.path());
        assert!(d.logins.is_empty() && d.not_checked.len() == 1, "{d:?}");
        let h = tempfile::tempdir().unwrap();
        let d = detect_hermes(h.path());
        assert!(
            d.not_checked[0].ends_with("config.yaml\" is missing"),
            "{d:?}"
        );
        // No home written yet.
        let d = detect_hermes(&h.path().join("x"));
        assert!(d.not_checked[0].contains("not written yet"), "{d:?}");
        // A file over the limit, checked while reading.
        let h = hermes_home(&provider_yaml("anthropic"), None, None);
        let spaces = vec![b' '; usize::try_from(MAX_FILE).unwrap() + 1];
        std::fs::write(h.path().join("auth.json"), spaces).unwrap();
        let d = detect_hermes(h.path());
        assert!(
            d.not_checked
                .iter()
                .any(|n| n.contains("auth.json") && n.contains("larger than 8 MiB")),
            "{d:?}"
        );
    }

    #[test]
    fn limited_reads_fail_past_the_limit() {
        let mut ok = Limited {
            inner: &b"abcd"[..],
            left: 4,
        };
        let mut s = String::new();
        ok.read_to_string(&mut s).unwrap();
        assert_eq!(s, "abcd");
        let mut over = Limited {
            inner: &b"abcde"[..],
            left: 4,
        };
        let e = over.read_to_string(&mut String::new()).unwrap_err();
        assert_eq!(e.to_string(), "larger than 8 MiB");
    }

    // ---------------------------------------------------------- OpenClaw

    struct Oc {
        dir: tempfile::TempDir,
    }

    impl Oc {
        fn new(config: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("openclaw.json"), config).unwrap();
            Self { dir }
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state-dir")
        }

        fn home(&self) -> PathBuf {
            self.dir.path().join("home")
        }

        /// An agent store as 2026.11.3 writes it.
        fn agent_db(&self, agent: &str, store: &str, state: Option<&str>) {
            let dir = self.state().join("agents").join(agent).join("agent");
            std::fs::create_dir_all(&dir).unwrap();
            let c = rusqlite::Connection::open(dir.join("openclaw-agent.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE auth_profile_store (store_key TEXT NOT NULL PRIMARY KEY, store_json TEXT NOT NULL, updated_at INTEGER NOT NULL) STRICT;
                 CREATE TABLE auth_profile_state (state_key TEXT NOT NULL PRIMARY KEY, state_json TEXT NOT NULL, updated_at INTEGER NOT NULL) STRICT;",
            )
            .unwrap();
            c.execute(
                "INSERT INTO auth_profile_store VALUES ('primary', ?1, 1)",
                [store],
            )
            .unwrap();
            if let Some(s) = state {
                c.execute(
                    "INSERT INTO auth_profile_state VALUES ('primary', ?1, 1)",
                    [s],
                )
                .unwrap();
            }
        }

        /// A legacy `auth-profiles.json` in `dir`.
        fn legacy(dir: &Path, store: &str) {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("auth-profiles.json"), store).unwrap();
        }

        /// The shared store in the state database (`marker`: the
        /// `auth.sharedStore` row, if any).
        fn shared_db(&self, store: &str, marker: Option<&str>) {
            let dir = self.state().join("state");
            std::fs::create_dir_all(&dir).unwrap();
            let c = rusqlite::Connection::open(dir.join("openclaw.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE config_machine_state (state_key TEXT NOT NULL PRIMARY KEY, value_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL) STRICT;",
            )
            .unwrap();
            let mut rows = vec![("authProfiles.store", store)];
            if let Some(m) = marker {
                rows.push(("auth.sharedStore", m));
            }
            for (k, v) in rows {
                c.execute(
                    "INSERT INTO config_machine_state VALUES (?1, ?2, 1)",
                    [k, v],
                )
                .unwrap();
            }
        }

        fn scope(&self) -> OpenClawScope {
            OpenClawScope {
                config_path: self.dir.path().join("openclaw.json"),
                state_dir: self.state(),
                agent_id: "research".to_owned(),
                home: Some(self.home()),
                agent_dir_env: None,
                state_dir_env_set: false,
            }
        }

        fn detect(&self) -> Detection {
            let d = detect_openclaw(&self.scope());
            assert_no_secret(&d);
            d
        }
    }

    fn defaults_model(m: &str) -> String {
        format!(
            r#"{{agents: {{defaults: {{model: {{primary: "{m}"}}}}, entries: {{research: {{workspace: "/w"}}}}}}}}"#
        )
    }

    fn profile(id: &str, provider: &str, kind: &str) -> String {
        let secret = match kind {
            "api_key" => format!(r#""key":"{SECRET}""#),
            "token" => format!(r#""token":"{SECRET}""#),
            _ => format!(r#""access":"{SECRET}","refresh":"{SECRET}","expires":1"#),
        };
        format!(r#""{id}":{{"type":"{kind}","provider":"{provider}",{secret}}}"#)
    }

    fn store(profiles: &[String]) -> String {
        format!(r#"{{"version":1,"profiles":{{{}}}}}"#, profiles.join(","))
    }

    #[test]
    fn openclaw_oauth_and_subscription_tokens_warn() {
        for (model, prof, want) in [
            (
                "openai/gpt-5.5",
                profile("openai:me", "openai", "oauth"),
                P::OpenaiCodex,
            ),
            (
                "openai-codex/gpt-5.5",
                profile("openai-codex:me", "openai-codex", "oauth"),
                P::OpenaiCodex,
            ),
            (
                "anthropic/claude-sonnet-5",
                profile("anthropic:default", "anthropic", "token"),
                P::AnthropicClaude,
            ),
            (
                "anthropic/claude-sonnet-5",
                profile("anthropic:me", "anthropic", "oauth"),
                P::AnthropicClaude,
            ),
            (
                "github-copilot/gpt-5",
                profile("github-copilot:github", "github-copilot", "token"),
                P::GithubCopilot,
            ),
            (
                "minimax-portal/MiniMax-M3",
                profile("minimax-portal:default", "minimax-portal", "oauth"),
                P::MinimaxPortal,
            ),
            ("xai/grok-5", profile("xai:me", "xai", "oauth"), P::XaiGrok),
            // The `x-ai` auth alias.
            ("xai/grok-5", profile("xai:me", "x-ai", "oauth"), P::XaiGrok),
            (
                "chutes/x",
                profile("chutes:me", "chutes", "oauth"),
                P::OtherOauth,
            ),
        ] {
            let oc = Oc::new(&defaults_model(model));
            oc.agent_db("research", &store(&[prof]), None);
            let d = oc.detect();
            assert_eq!(d.providers(), [want], "{model}: {d:?}");
            assert!(d.not_checked.is_empty(), "{d:?}");
        }
    }

    #[test]
    fn openclaw_api_keys_do_not_warn() {
        for (model, prof) in [
            ("openai/gpt-5.5", profile("openai:key", "openai", "api_key")),
            (
                "anthropic/claude-sonnet-5",
                profile("anthropic:key", "anthropic", "api_key"),
            ),
            (
                "openrouter/x",
                profile("openrouter:default", "openrouter", "oauth"),
            ),
            // A pasted token for another provider is not known to be a plan.
            ("mistral/x", profile("mistral:manual", "mistral", "token")),
        ] {
            let oc = Oc::new(&defaults_model(model));
            oc.agent_db("research", &store(&[prof]), None);
            let d = oc.detect();
            assert!(
                d.logins.is_empty() && d.not_checked.is_empty(),
                "{model}: {d:?}"
            );
        }
        // A profile for another provider (B's other agents' model).
        let oc = Oc::new(&defaults_model("openrouter/x"));
        oc.agent_db(
            "research",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        assert_none(&oc.detect());
        // No stores at all.
        assert_none(&Oc::new(&defaults_model("openai/gpt-5.5")).detect());
        // An OAuth profile with neither token is not usable.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            r#"{"version":1,"profiles":{"openai:me":{"type":"oauth","provider":"openai","expires":1}}}"#,
            None,
        );
        assert_none(&oc.detect());
        // Mode 2: the entry's model is the loopback proxy, without
        // fallbacks.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openai/gpt-5.5", fallbacks: ["openai/gpt-5.5"]}}, entries: {research: {model: {primary: "batonly-mode2/m", fallbacks: []}}}}}"#,
        );
        oc.agent_db(
            "research",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        assert_none(&oc.detect());
    }

    /// H1: every fallback is checked, the entry's own list replacing the
    /// defaults' (a string model has none).
    #[test]
    fn openclaw_checks_every_fallback() {
        let oauth = store(&[profile("openai:me", "openai", "oauth")]);
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openrouter/x", fallbacks: ["anthropic/c", "openai/gpt-5.5"]}}, entries: {research: {}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0].evidence.starts_with(
                "fallback model openai/gpt-5.5: one of the openai auth profiles OpenClaw can use"
            ),
            "{d:?}"
        );
        // The entry's own fallbacks.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openrouter/x"}}, entries: {research: {model: {primary: "openrouter/y", fallbacks: ["openai/gpt-5.5"]}}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // A bare fallback is on the primary's provider, not OpenClaw's
        // default one.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openrouter/x", fallbacks: ["gpt-5.5"]}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_none(&oc.detect());
        // A string model on the entry: no fallbacks.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openrouter/x", fallbacks: ["openai/gpt-5.5"]}}, entries: {research: {model: "openrouter/y"}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_none(&oc.detect());
        // A fallback alias.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: {primary: "openrouter/x", fallbacks: ["smart"]}, models: {"openai/gpt-5.5": {alias: "Smart"}}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
    }

    /// H1: any eligible profile in the order counts, not only the first:
    /// OpenClaw rotates to the next on cooldown or failure.
    #[test]
    fn openclaw_warns_when_any_profile_in_the_order_is_a_subscription() {
        let both = store(&[
            profile("openai:key", "openai", "api_key"),
            profile("openai:me", "openai", "oauth"),
        ]);
        // No order: both are candidates.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db("research", &both, None);
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(d.logins[0].evidence.contains("is type oauth"), "{d:?}");
        assert!(d.logins[0].message().contains("can use"), "{d:?}");
        // [key, oauth] in the stored order: the OAuth one is still reached.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &both,
            Some(r#"{"order":{"openai":["openai:key","openai:me"]}}"#),
        );
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // An order that leaves the OAuth profile out.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &both,
            Some(r#"{"order":{"openai":["openai:key"]}}"#),
        );
        assert_none(&oc.detect());
        // auth.order in openclaw.json does too.
        let oc = Oc::new(
            r#"{auth: {order: {openai: ["openai:key"]}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &both, None);
        assert_none(&oc.detect());
        // The stored order beats auth.order.
        let oc = Oc::new(
            r#"{auth: {order: {openai: ["openai:key"]}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db(
            "research",
            &both,
            Some(r#"{"order":{"openai":["openai:me"]}}"#),
        );
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // auth.profiles limits the candidates, and its mode must match.
        let oc = Oc::new(
            r#"{auth: {profiles: {"openai:key": {provider: "openai", mode: "api_key"}}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &both, None);
        assert_none(&oc.detect());
        let oc = Oc::new(
            r#"{auth: {profiles: {"openai:me": {provider: "openai", mode: "api_key"}}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &both, None);
        assert_none(&oc.detect());
        // The shared agent's own model beats the default.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "openrouter/x"}, entries: {research: {model: "openai/gpt-5.5"}}}}"#,
        );
        oc.agent_db("research", &both, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
    }

    /// The order's edge cases, as `resolveAuthProfileOrderWithMetadata`.
    #[test]
    fn openclaw_order_edge_cases_follow_openclaw() {
        let oauth = profile("openai:me", "openai", "oauth");
        // An explicit order whose profiles exist but none is eligible:
        // nothing, no fall-through to the other stored profiles.
        let unusable = r#""openai:dead":{"type":"oauth","provider":"openai"}"#.to_owned();
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &store(&[unusable, oauth.clone()]),
            Some(r#"{"order":{"openai":["openai:dead"]}}"#),
        );
        assert_none(&oc.detect());
        // A stored order whose profiles are all gone (stale IDs): the
        // stored profiles.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &store(std::slice::from_ref(&oauth)),
            Some(r#"{"order":{"openai":["openai:gone"]}}"#),
        );
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // Stale auth.profiles IDs: the stored profiles too.
        let oc = Oc::new(
            r#"{auth: {profiles: {"openai:gone": {provider: "openai", mode: "oauth"}}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &store(std::slice::from_ref(&oauth)), None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // A stale auth.order with no auth.profiles: no repair, nothing.
        let oc = Oc::new(
            r#"{auth: {order: {openai: ["openai:gone"]}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &store(std::slice::from_ref(&oauth)), None);
        assert_none(&oc.detect());
        // `models.providers.<p>.auth: "api-key"` with a key: the config's
        // key, not the profiles.
        let oc = Oc::new(&format!(
            r#"{{models: {{providers: {{openai: {{auth: "api-key", apiKey: "{SECRET}"}}}}}}, agents: {{defaults: {{model: "openai/gpt-5.5"}}}}}}"#
        ));
        oc.agent_db("research", &store(std::slice::from_ref(&oauth)), None);
        assert_none(&oc.detect());
        // A key without `auth: "api-key"` does not suppress them; a
        // SecretRef one does.
        let oc = Oc::new(&format!(
            r#"{{models: {{providers: {{openai: {{apiKey: "{SECRET}"}}}}}}, agents: {{defaults: {{model: "openai/gpt-5.5"}}}}}}"#
        ));
        oc.agent_db("research", &store(std::slice::from_ref(&oauth)), None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        let oc = Oc::new(
            r#"{models: {providers: {openai: {apiKey: {source: "env", id: "OPENAI_API_KEY"}}}}, agents: {defaults: {model: "openai/gpt-5.5"}}}"#,
        );
        oc.agent_db("research", &store(std::slice::from_ref(&oauth)), None);
        assert_none(&oc.detect());
        // An expired setup token is not usable.
        let oc = Oc::new(&defaults_model("anthropic/claude-sonnet-5"));
        oc.agent_db(
            "research",
            &format!(
                r#"{{"profiles":{{"anthropic:t":{{"type":"token","provider":"anthropic","token":"{SECRET}","expires":1}}}}}}"#
            ),
            None,
        );
        assert_none(&oc.detect());
    }

    /// M1: OpenClaw's `splitTrailingAuthProfile`, and a pin never printed.
    #[test]
    fn a_pinned_profile_splits_like_openclaw_and_is_never_printed() {
        for (raw, model, profile) in [
            (
                "openai/gpt-5.5@me@example.com",
                "openai/gpt-5.5",
                Some("me@example.com"),
            ),
            (
                "openai/gpt-5.5@openai:key",
                "openai/gpt-5.5",
                Some("openai:key"),
            ),
            (
                "anthropic/claude-3@20250101",
                "anthropic/claude-3@20250101",
                None,
            ),
            (
                "anthropic/claude-3@20250101@work",
                "anthropic/claude-3@20250101",
                Some("work"),
            ),
            ("ollama/llama@q4_k_m", "ollama/llama@q4_k_m", None),
            ("ollama/llama@IQ3_XS@p", "ollama/llama@IQ3_XS", Some("p")),
            ("mlx/m@8bit@p", "mlx/m@8bit", Some("p")),
            // `i?q\d+(?:_[a-z0-9]+)*` takes `_8bit` as a part.
            ("mlx/m@q4_8bit", "mlx/m@q4_8bit", None),
            ("mlx/m@Q4_8bit@p", "mlx/m@Q4_8bit", Some("p")),
            ("mlx/m@4_8bit@p", "mlx/m", Some("4_8bit@p")),
            ("mlx/m@bit@p", "mlx/m", Some("bit@p")),
            ("a@b/model", "a@b/model", None),
            ("@x", "@x", None),
            ("gpt-5.5@p", "gpt-5.5", Some("p")),
            ("openai/gpt@", "openai/gpt@", None),
            ("  ", "", None),
        ] {
            assert_eq!(
                split_trailing_auth_profile(raw),
                (model.to_owned(), profile.map(str::to_owned)),
                "{raw}"
            );
        }
        // An email-shaped pin on an OAuth profile: found, never printed.
        let pin = "me@example.com";
        let oc = Oc::new(&defaults_model(&format!("openai/gpt-5.5@{pin}")));
        oc.agent_db(
            "research",
            &store(&[
                profile(pin, "openai", "oauth"),
                profile("openai:key", "openai", "api_key"),
            ]),
            Some(r#"{"order":{"openai":["openai:key"]}}"#),
        );
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0]
                .evidence
                .contains("the openai auth profile the model pins"),
            "{d:?}"
        );
        // A bare model with an email-shaped pin.
        let oc = Oc::new(&defaults_model(&format!("gpt-5.5@{pin}")));
        oc.agent_db("research", &store(&[profile(pin, "openai", "oauth")]), None);
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0].evidence.starts_with("model openai/gpt-5.5:"),
            "{d:?}"
        );
        // A pin to a key leaves the order's other profiles reachable.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5@openai:key"));
        oc.agent_db(
            "research",
            &store(&[
                profile("openai:key", "openai", "api_key"),
                profile("openai:me", "openai", "oauth"),
            ]),
            None,
        );
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
    }

    /// M4: aliases and OpenClaw's implicit default model resolve.
    #[test]
    fn openclaw_resolves_aliases_and_the_implicit_default() {
        let oauth = store(&[profile("openai:me", "openai", "oauth")]);
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "smart", models: {"openai/gpt-5.5": {alias: "smart"}}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0].evidence.starts_with("model openai/gpt-5.5:"),
            "{d:?}"
        );
        // The entry's alias wins over the defaults'.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "smart", models: {"openrouter/x": {alias: "smart"}}}, entries: {research: {models: {"openai/gpt-5.5": {alias: "smart"}}}}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // No model at all: OpenClaw's default, openai/gpt-6-astra.
        let oc = Oc::new(r"{agents: {defaults: {}}}");
        oc.agent_db("research", &oauth, None);
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(
            d.logins[0]
                .evidence
                .starts_with("default model openai/gpt-6-astra:"),
            "{d:?}"
        );
        // ... unless models.providers names another first.
        let oc = Oc::new(r#"{models: {providers: {openrouter: {models: [{id: "x"}]}}}}"#);
        oc.agent_db("research", &oauth, None);
        assert_none(&oc.detect());
        // A bare model on the one provider that lists it.
        let oc = Oc::new(
            r#"{models: {providers: {openrouter: {models: [{id: "m1"}]}}}, agents: {defaults: {model: "m1"}}}"#,
        );
        oc.agent_db("research", &oauth, None);
        assert_none(&oc.detect());
        // A model that is not a string: the default.
        let oc = Oc::new(r"{agents: {defaults: {model: 7}}}");
        assert_eq!(oc.detect(), Detection::default());
    }

    /// The runtimes: `claude-cli` (model, provider-level and `provider/*`
    /// policy), `google-gemini-cli`, `codex`.
    #[test]
    fn openclaw_cli_runtimes() {
        // The claude-cli runtime with no profile: Claude Code's own login.
        for cfg in [
            r#"{agents: {defaults: {model: "anthropic/claude-sonnet-5", models: {"anthropic/claude-sonnet-5": {agentRuntime: {id: "claude-cli"}}}}}}"#,
            r#"{agents: {defaults: {model: "anthropic/claude-sonnet-5", models: {"anthropic/*": {agentRuntime: {id: "claude-cli"}}}}}}"#,
            r#"{models: {providers: {anthropic: {agentRuntime: {id: "claude-cli"}}}}, agents: {defaults: {model: "anthropic/claude-sonnet-5"}}}"#,
            r#"{models: {providers: {anthropic: {models: [{id: "claude-sonnet-5", agentRuntime: {id: "Claude-CLI"}}]}}}, agents: {defaults: {model: "anthropic/claude-sonnet-5"}}}"#,
            r#"{agents: {defaults: {model: "claude-cli/claude-sonnet-5"}}}"#,
        ] {
            let d = Oc::new(cfg).detect();
            assert_eq!(d.providers(), [P::AnthropicClaude], "{cfg}: {d:?}");
            assert!(
                d.logins[0].evidence.contains("Claude Code's own login"),
                "{d:?}"
            );
        }
        let cli = r#"{agents: {defaults: {model: "anthropic/claude-sonnet-5", models: {"anthropic/*": {agentRuntime: {id: "claude-cli"}}}}}}"#;
        // An anthropic API key profile is not used by the CLI: still the
        // native login.
        let oc = Oc::new(cli);
        oc.agent_db(
            "research",
            &store(&[profile("anthropic:key", "anthropic", "api_key")]),
            None,
        );
        assert!(
            oc.detect().logins[0]
                .evidence
                .contains("Claude Code's own login")
        );
        // A setup token profile is.
        let oc = Oc::new(cli);
        oc.agent_db(
            "research",
            &store(&[profile("anthropic:tok", "anthropic", "token")]),
            None,
        );
        let d = oc.detect();
        assert!(d.logins[0].evidence.contains("of type token"), "{d:?}");
        // A pin to the API key: the key.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "anthropic/claude-sonnet-5@anthropic:key", models: {"anthropic/*": {agentRuntime: {id: "claude-cli"}}}}}}"#,
        );
        oc.agent_db(
            "research",
            &store(&[profile("anthropic:key", "anthropic", "api_key")]),
            None,
        );
        assert_none(&oc.detect());
        // The Gemini CLI: its own login is not checked; an OAuth profile
        // warns; a google API key does not.
        let gem = r#"{agents: {defaults: {model: "google/gemini-3-pro", models: {"google/*": {agentRuntime: {id: "google-gemini-cli"}}}}}}"#;
        let d = Oc::new(gem).detect();
        assert!(d.logins.is_empty(), "{d:?}");
        assert!(d.not_checked[0].contains("Gemini CLI's own login"), "{d:?}");
        let oc = Oc::new(gem);
        oc.agent_db(
            "research",
            &store(&[profile(
                "google-gemini-cli:me",
                "google-gemini-cli",
                "oauth",
            )]),
            None,
        );
        assert_eq!(oc.detect().providers(), [P::GoogleGemini]);
        let oc = Oc::new(gem);
        oc.agent_db(
            "research",
            &store(&[profile("google:key", "google", "api_key")]),
            None,
        );
        assert_eq!(oc.detect(), Detection::default());
        // Codex (and its codex-app-server alias): not checked, and its
        // openai profiles still are.
        for id in ["codex", "codex-app-server"] {
            let oc = Oc::new(&format!(
                r#"{{agents: {{defaults: {{model: "openai/gpt-5.5", models: {{"openai/gpt-5.5": {{agentRuntime: {{id: "{id}"}}}}}}}}}}}}"#
            ));
            oc.agent_db(
                "research",
                &store(&[profile("openai:me", "openai", "oauth")]),
                None,
            );
            let d = oc.detect();
            assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
            assert!(d.not_checked[0].contains("codex runtime"), "{d:?}");
        }
    }

    /// M3: subscription tokens from OpenClaw's `.env` files and `env`,
    /// names only; the gateway's own environment is a limit.
    #[test]
    fn openclaw_environment_tokens() {
        let model = defaults_model("anthropic/claude-sonnet-5");
        let oc = Oc::new(&model);
        std::fs::create_dir_all(oc.state()).unwrap();
        std::fs::write(
            oc.state().join(".env"),
            format!("ANTHROPIC_OAUTH_TOKEN={SECRET}\n"),
        )
        .unwrap();
        let d = oc.detect();
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        assert!(
            d.logins[0].evidence.ends_with("sets ANTHROPIC_OAUTH_TOKEN"),
            "{d:?}"
        );
        assert_eq!(d.limits.len(), 1, "{d:?}");
        // Empty: not set. An API key: no warning.
        for env in ["ANTHROPIC_OAUTH_TOKEN=\n", "ANTHROPIC_API_KEY=x\n"] {
            let oc = Oc::new(&model);
            std::fs::create_dir_all(oc.state()).unwrap();
            std::fs::write(oc.state().join(".env"), env).unwrap();
            let d = oc.detect();
            assert!(d.logins.is_empty(), "{env}: {d:?}");
            assert!(!d.limits.is_empty(), "{d:?}");
        }
        // openclaw.json env: `vars` and top-level names.
        for cfg in [
            format!(
                r#"{{env: {{vars: {{COPILOT_GITHUB_TOKEN: "{SECRET}"}}}}, agents: {{defaults: {{model: "github-copilot/gpt-5"}}}}}}"#
            ),
            format!(
                r#"{{env: {{COPILOT_GITHUB_TOKEN: "{SECRET}", shellEnv: {{enabled: true}}}}, agents: {{defaults: {{model: "github-copilot/gpt-5"}}}}}}"#
            ),
        ] {
            let d = Oc::new(&cfg).detect();
            assert_eq!(d.providers(), [P::GithubCopilot], "{cfg}: {d:?}");
            assert!(
                d.logins[0]
                    .evidence
                    .contains("openclaw.json\" env sets COPILOT_GITHUB_TOKEN"),
                "{d:?}"
            );
        }
        // `auth: "token"` makes an API key variable a token login.
        let d = Oc::new(&format!(
            r#"{{env: {{ANTHROPIC_API_KEY: "{SECRET}"}}, models: {{providers: {{anthropic: {{auth: "token"}}}}}}, agents: {{defaults: {{model: "anthropic/claude-sonnet-5"}}}}}}"#
        ))
        .detect();
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        // gateway.env in the default state directory.
        let oc = Oc::new(&model);
        let gw = oc.home().join(".config/openclaw");
        std::fs::create_dir_all(&gw).unwrap();
        std::fs::write(
            gw.join("gateway.env"),
            format!("ANTHROPIC_OAUTH_TOKEN={SECRET}\n"),
        )
        .unwrap();
        // `$OPENCLAW_STATE_DIR` set to another directory: skipped, as
        // OpenClaw skips it (`hasExplicitNonDefaultStateDir`).
        let mut scope = oc.scope();
        scope.state_dir_env_set = true;
        assert_none(&detect_openclaw(&scope));
        // Not set (the state directory from `[runtime] state_dir` or the
        // config's folder): read.
        scope.state_dir_env_set = false;
        assert_eq!(detect_openclaw(&scope).providers(), [P::AnthropicClaude]);
        // Set, but to the default directory: read.
        scope.state_dir_env_set = true;
        scope.state_dir = oc.home().join(".openclaw");
        assert_eq!(detect_openclaw(&scope).providers(), [P::AnthropicClaude]);
        // Chutes (the external plugin): its OAuth token is an OAuth login,
        // its API key (read first) is not.
        let chutes = defaults_model("chutes/zai-org/GLM-5.2-TEE");
        for (env, want) in [
            (
                format!("CHUTES_OAUTH_TOKEN={SECRET}\n"),
                vec![P::OtherOauth],
            ),
            (
                format!("CHUTES_API_KEY={SECRET}\nCHUTES_OAUTH_TOKEN={SECRET}\n"),
                vec![],
            ),
        ] {
            let oc = Oc::new(&chutes);
            std::fs::create_dir_all(oc.state()).unwrap();
            std::fs::write(oc.state().join(".env"), &env).unwrap();
            let d = oc.detect();
            assert_eq!(d.providers(), want, "{d:?}");
            assert!(d.limits[0].contains("CHUTES_OAUTH_TOKEN"), "{d:?}");
        }
        // No limit for a provider with no such variable.
        assert_eq!(
            Oc::new(&defaults_model("openai/gpt-5.5")).detect().limits,
            Vec::<String>::new()
        );
    }

    #[test]
    fn openclaw_reads_the_shared_and_legacy_stores() {
        // The shared store in the state database, read through by the
        // shared agent.
        let oc = Oc::new(&defaults_model("anthropic/claude-sonnet-5"));
        oc.shared_db(
            &store(&[profile("anthropic:default", "anthropic", "token")]),
            Some(r#"{"location":"state-db"}"#),
        );
        assert_eq!(oc.detect().providers(), [P::AnthropicClaude]);
        // ... with the agent's own API key over it (same profile ID).
        oc.agent_db(
            "research",
            &store(&[profile("anthropic:default", "anthropic", "api_key")]),
            None,
        );
        assert_none(&oc.detect());
        // No marker: legacy-main, the state database is not read.
        let oc = Oc::new(&defaults_model("anthropic/claude-sonnet-5"));
        oc.shared_db(
            &store(&[profile("anthropic:default", "anthropic", "token")]),
            None,
        );
        assert_none(&oc.detect());
        // An unknown marker: not checked.
        let oc = Oc::new(&defaults_model("anthropic/claude-sonnet-5"));
        oc.shared_db("{}", Some(r#"{"location":"elsewhere"}"#));
        let d = oc.detect();
        assert!(d.not_checked[0].contains("auth.sharedStore"), "{d:?}");
        // The main agent's store (no state-db marker, and no sole or
        // default entry to inherit from instead).
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "openai/gpt-5.5"}, entries: {research: {}, other: {}}}}"#,
        );
        oc.agent_db(
            "main",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // A legacy auth-profiles.json (no database).
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        Oc::legacy(
            &oc.state().join("agents/research/agent"),
            &store(&[profile("openai:me", "openai", "oauth")]),
        );
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(d.logins[0].evidence.contains("auth-profiles.json"), "{d:?}");
    }

    /// The state-db marker decides before `authInheritance`, which picks
    /// the folder only in `legacy-main`; `agentDir` takes `~`.
    #[test]
    fn openclaw_shared_store_precedence_and_paths() {
        let oauth = store(&[profile("openai:me", "openai", "oauth")]);
        let inherit = r#"{agents: {defaults: {model: "openai/gpt-5.5", authInheritance: {agentId: "owner"}}, entries: {research: {}, owner: {}}}}"#;
        // legacy-main: the owner's store is inherited.
        let oc = Oc::new(inherit);
        oc.agent_db("owner", &oauth, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // state-db: the state database's store, whatever authInheritance
        // says.
        let oc = Oc::new(inherit);
        oc.agent_db("owner", &oauth, None);
        oc.shared_db(
            &store(&[profile("openai:key", "openai", "api_key")]),
            Some(r#"{"location":"state-db"}"#),
        );
        assert_none(&oc.detect());
        // Without authInheritance, the one entry marked default owns it.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "openai/gpt-5.5"}, entries: {research: {}, boss: {default: true}}}}"#,
        );
        oc.agent_db("boss", &oauth, None);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // An agentDir with ~ is under OpenClaw's home.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "openai/gpt-5.5"}, entries: {research: {agentDir: "~/agents/r"}}}}"#,
        );
        Oc::legacy(&oc.home().join("agents/r"), &oauth);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
        // agents.list works like entries.
        let oc = Oc::new(
            r#"{agents: {defaults: {model: "openai/gpt-5.5"}, list: [{id: "Research", agentDir: "~/agents/l"}]}}"#,
        );
        Oc::legacy(&oc.home().join("agents/l"), &oauth);
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
    }

    /// M2: a WAL-mode store with no `-wal` content is opened `immutable`,
    /// and no `-wal` or `-shm` file is left behind.
    #[test]
    fn a_wal_store_is_read_without_creating_wal_files() {
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        let db = oc
            .state()
            .join("agents/research/agent/openclaw-agent.sqlite");
        {
            let c = rusqlite::Connection::open(&db).unwrap();
            let mode: String = c
                .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
        }
        let side = |s: &str| {
            let mut p = db.as_os_str().to_owned();
            p.push(s);
            PathBuf::from(p)
        };
        assert!(!side("-wal").exists() && !side("-shm").exists());
        let d = oc.detect();
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(!side("-wal").exists(), "a -wal file was created");
        assert!(!side("-shm").exists(), "a -shm file was created");
        assert!(
            sqlite_immutable_uri(Path::new("/a b/c%d.sqlite"))
                .is_some_and(|u| u == "file:///a%20b/c%25d.sqlite?immutable=1")
        );
    }

    /// A database OpenClaw holds locked is not checked, and says it is
    /// busy (not "not an OpenClaw database").
    #[test]
    fn a_locked_store_is_not_checked_and_says_busy() {
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db(
            "research",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        let db = oc
            .state()
            .join("agents/research/agent/openclaw-agent.sqlite");
        let holder = rusqlite::Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let d = oc.detect();
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        assert!(d.not_checked[0].contains("busy"), "{d:?}");
        holder.execute_batch("ROLLBACK").unwrap();
        assert_eq!(oc.detect().providers(), [P::OpenaiCodex]);
    }

    #[test]
    fn openclaw_unreadable_files_are_not_checked() {
        let oc = Oc::new("{agents: ");
        let d = oc.detect();
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        assert!(d.not_checked[0].contains("openclaw.json"), "{d:?}");
        // A database file that is not SQLite.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        let dir = oc.state().join("agents/research/agent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("openclaw-agent.sqlite"),
            format!("garbage {SECRET}"),
        )
        .unwrap();
        let d = oc.detect();
        assert!(d.logins.is_empty(), "{d:?}");
        assert!(d.not_checked[0].contains("not a SQLite database"), "{d:?}");
        // store_json that is not JSON.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        oc.agent_db("research", &format!("{{\"profiles\": {SECRET}"), None);
        let d = oc.detect();
        assert!(d.logins.is_empty(), "{d:?}");
        assert_eq!(d.not_checked.len(), 1, "{d:?}");
        assert!(d.not_checked[0].contains("auth_profile_store"), "{d:?}");
        // A SQLite file that is not OpenClaw's.
        let oc = Oc::new(&defaults_model("openai/gpt-5.5"));
        let other = oc.state().join("agents/research/agent");
        std::fs::create_dir_all(&other).unwrap();
        rusqlite::Connection::open(other.join("openclaw-agent.sqlite"))
            .unwrap()
            .execute_batch("CREATE TABLE t (x)")
            .unwrap();
        let d = oc.detect();
        assert!(
            d.not_checked[0].contains("not an OpenClaw database"),
            "{d:?}"
        );
        // The config missing.
        let oc = Oc::new("{}");
        std::fs::remove_file(oc.dir.path().join("openclaw.json")).unwrap();
        assert!(oc.detect().not_checked[0].ends_with("openclaw.json\" is missing"));
        // A path from B's config is quoted and stays on one line.
        assert_eq!(
            shown_path(Path::new("/x\nforged\u{1b}[2J")),
            r#""/x\nforged\u{1b}[2J""#
        );
        // (A file name with a line break: not on Windows.)
        if cfg!(unix) {
            let oc = Oc::new("{}");
            let dir = oc.dir.path().join("a\nbatonly-connector: forged");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("openclaw-agent.sqlite"), "garbage").unwrap();
            std::fs::write(
                oc.dir.path().join("openclaw.json"),
                format!(
                    r#"{{agents: {{defaults: {{model: "openai/gpt-5.5"}}, entries: {{research: {{workspace: "/w", agentDir: {}}}}}}}}}"#,
                    serde_json::to_string(&dir.display().to_string()).unwrap()
                ),
            )
            .unwrap();
            let d = oc.detect();
            assert_eq!(d.not_checked.len(), 1, "{d:?}");
            assert!(d.not_checked[0].contains("a\\nbatonly-connector"), "{d:?}");
            for l in log_lines(&d) {
                assert_eq!(l.lines().count(), 1, "{l}");
            }
        }
    }

    #[test]
    fn the_state_dir_and_home_follow_openclaw() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let cfg = Path::new("/etc/oc/openclaw.json");
        assert_eq!(
            openclaw_state_dir(
                Some(Path::new("/s")),
                cfg,
                &env(&[("OPENCLAW_STATE_DIR", "/e")])
            ),
            Some(PathBuf::from("/s"))
        );
        assert_eq!(
            openclaw_state_dir(None, cfg, &env(&[("OPENCLAW_STATE_DIR", "/e")])),
            Some(PathBuf::from("/e"))
        );
        assert_eq!(
            openclaw_state_dir(
                None,
                cfg,
                &env(&[("OPENCLAW_STATE_DIR", "~/st"), ("HOME", "/h")])
            ),
            Some(Path::new("/h").join("st"))
        );
        assert_eq!(
            openclaw_state_dir(
                None,
                Path::new("/h/.openclaw-work/openclaw.json"),
                &env(&[("HOME", "/h")])
            ),
            Some(PathBuf::from("/h/.openclaw-work"))
        );
        assert_eq!(
            openclaw_state_dir(None, cfg, &env(&[("HOME", "/h")])),
            Some(PathBuf::from("/h/.openclaw"))
        );
        assert_eq!(
            openclaw_state_dir(None, cfg, &env(&[("HOME", "/h"), ("OPENCLAW_HOME", "/oh")])),
            Some(PathBuf::from("/oh/.openclaw"))
        );
        assert_eq!(
            openclaw_home(&env(&[("HOME", "/h"), ("OPENCLAW_HOME", "~/oc")])),
            Some(Path::new("/h").join("oc"))
        );
        assert_eq!(
            openclaw_home(&env(&[("HOME", " undefined "), ("USERPROFILE", "/u")])),
            Some(PathBuf::from("/u"))
        );
        assert_eq!(openclaw_state_dir(None, cfg, &env(&[])), None);
    }

    #[test]
    fn values_and_lines_are_stable() {
        let names: Vec<&str> = SubscriptionProvider::ALL
            .iter()
            .map(|p| p.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "openai_codex",
                "anthropic_claude",
                "nous_portal",
                "github_copilot",
                "google_gemini",
                "qwen_portal",
                "minimax_portal",
                "xai_grok",
                "other_oauth"
            ]
        );
        let d = Detection {
            logins: vec![SubscriptionLogin {
                provider: P::OpenaiCodex,
                runtime_provider: "openai".into(),
                evidence: "x".into(),
            }],
            not_checked: vec!["/a could not be read (b)".into()],
            limits: vec!["c".into()],
        };
        let l = log_lines(&d);
        assert_eq!(l.len(), 3);
        assert!(
            l[0].starts_with(
                "batonly-connector: warning: subscription_login_warning {provider=openai_codex}: the shared agent's model (openai) can use a ChatGPT/Codex login (x)"
            ),
            "{l:?}"
        );
        assert_eq!(
            l[1],
            "batonly-connector: subscription check: not checked: /a could not be read (b)"
        );
        assert_eq!(
            l[2],
            "batonly-connector: subscription check: not checked: c"
        );
        assert_eq!(safe("a b/c:d-e_f.g\u{1b}"), "a?b/c:d-e_f.g?");
        assert_eq!(safe(&"x".repeat(130)).len(), 123);
    }

    /// The typed views of `agents` and `auth`: a member of another shape
    /// is ignored (as OpenClaw ignores it), never a parse failure, and
    /// members the check doesn't read are skipped.
    #[test]
    fn openclaw_config_views_tolerate_other_shapes() {
        let oc = Oc::new(&format!(
            r#"{{
            agents: {{
                defaults: {{model: 5, models: [], authInheritance: "x"}},
                ownership: 1,
                entries: {{
                    research: {{workspace: "/w", model: {{primary: 3, fallbacks: "x"}}, models: {{"a/b": "c", "openai/gpt-5.5": {{alias: 7, agentRuntime: "pi"}}}}, agentDir: 4, default: "yes", tools: {{token: "{SECRET}"}}}},
                    other: "x",
                }},
            }},
            auth: {{profiles: {{p: 1}}, order: {{openai: "p", anthropic: [1, "q"]}}}},
            }}"#
        ));
        let d = oc.detect();
        assert!(d.not_checked.is_empty(), "{d:?}");
        assert_none(&d);
        // A repeated key keeps its first place and takes the last value.
        let o: Ordered<u32> = json5::from_str("{b: 1, a: 2, b: 3}").unwrap();
        assert_eq!(o.0, [("b".to_owned(), 3), ("a".to_owned(), 2)]);
        // A profile config entry that is not an object makes the stored
        // profile ineligible, as before.
        let oc = Oc::new(
            r#"{auth: {profiles: {"openai:me": 1}}, agents: {defaults: {model: "openai/gpt-5.5"}, entries: {research: {workspace: "/w"}}}}"#,
        );
        oc.agent_db(
            "research",
            &store(&[profile("openai:me", "openai", "oauth")]),
            None,
        );
        assert_none(&oc.detect());
    }

    fn primary_of(config: &str) -> OcModel {
        let scope = OpenClawScope {
            config_path: "/nonexistent/openclaw.json".into(),
            state_dir: "/nonexistent/state".into(),
            agent_id: "research".to_owned(),
            home: None,
            agent_dir_env: None,
            state_dir_env_set: false,
        };
        let cfg: OcConfig = json5::from_str(config).unwrap();
        let entry = oc_roster(cfg.agents.get())
            .unwrap_or_default()
            .into_iter()
            .find(|(k, _)| k == "research")
            .map_or_else(OcAgentEntry::default, |(_, e)| e.clone());
        super::Oc {
            scope: &scope,
            cfg,
            entry,
            store: None,
            env: None,
        }
        .primary()
    }

    /// A bare model with a pin: its provider is inferred from the whole
    /// text, pin and all, as `resolveConfiguredModelRef` does.
    #[test]
    fn a_pinned_bare_model_infers_its_provider_from_the_whole_text() {
        let m = primary_of(
            r#"{agents: {defaults: {model: "claude-x@work", models: {"anthropic/claude-x@work": {}}}}}"#,
        );
        assert_eq!(
            (m.provider.as_str(), m.model.as_str(), m.pin.as_deref()),
            ("anthropic", "claude-x", Some("work"))
        );
        let m = primary_of(
            r#"{agents: {defaults: {model: "claude-x", models: {"anthropic/claude-x": {}}}}}"#,
        );
        assert_eq!((m.provider.as_str(), m.pin), ("anthropic", None));
    }

    /// With no inherited owner configured, the shared store is OpenClaw's
    /// shared main folder: `main`'s, and `$OPENCLAW_AGENT_DIR`'s as well
    /// when set.
    #[test]
    fn openclaw_agent_dir_is_the_shared_main_folder_without_an_owner() {
        let roster = r#"entries: {research: {workspace: "/w"}, other: {workspace: "/o"}}"#;
        let oc = Oc::new(&format!(
            r#"{{agents: {{defaults: {{model: "openai/gpt-5.5"}}, {roster}}}}}"#
        ));
        let shared = oc.dir.path().join("env-agent");
        Oc::legacy(&shared, &store(&[profile("openai:me", "openai", "oauth")]));
        let mut scope = oc.scope();
        assert_none(&detect_openclaw(&scope));
        scope.agent_dir_env = Some(shared.clone());
        let d = detect_openclaw(&scope);
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        assert!(d.logins[0].evidence.contains("env-agent"), "{d:?}");
        // Main's folder is still read with the variable set: a login there
        // counts too, and the variable's folder wins on the same profile.
        let main = oc.state().join("agents").join("main").join("agent");
        Oc::legacy(&main, &store(&[profile("openai:me", "openai", "api_key")]));
        let d = detect_openclaw(&scope);
        assert_eq!(d.providers(), [P::OpenaiCodex], "{d:?}");
        let oc2 = Oc::new(&format!(
            r#"{{agents: {{defaults: {{model: "anthropic/claude-x"}}, {roster}}}}}"#
        ));
        let main2 = oc2.state().join("agents").join("main").join("agent");
        Oc::legacy(
            &main2,
            &store(&[profile("anthropic:me", "anthropic", "token")]),
        );
        let mut scope2 = oc2.scope();
        scope2.agent_dir_env = Some(oc2.dir.path().join("empty-env-agent"));
        let d = detect_openclaw(&scope2);
        assert_eq!(d.providers(), [P::AnthropicClaude], "{d:?}");
        assert!(d.logins[0].evidence.contains("main"), "{d:?}");
        // An owner configured: its folder, not $OPENCLAW_AGENT_DIR.
        let oc = Oc::new(&format!(
            r#"{{agents: {{defaults: {{model: "openai/gpt-5.5", authInheritance: {{agentId: "other"}}}}, {roster}}}}}"#
        ));
        let mut scope = oc.scope();
        scope.agent_dir_env = Some(shared);
        assert_none(&detect_openclaw(&scope));
        // Read from the environment, `~` expanded with OpenClaw's home.
        let env = |k: &str| match k {
            "HOME" => Some(OsString::from("/h")),
            "OPENCLAW_AGENT_DIR" => Some(OsString::from(" ~/agent ")),
            "OPENCLAW_STATE_DIR" => Some(OsString::from("")),
            _ => None,
        };
        let s =
            OpenClawScope::resolve(None, Path::new("/c/openclaw.json"), "research", &env).unwrap();
        assert_eq!(s.agent_dir_env, Some(PathBuf::from("/h/agent")));
        assert!(s.state_dir_env_set);
        let s = OpenClawScope::resolve(None, Path::new("/c/openclaw.json"), "research", &|k| {
            (k == "HOME").then(|| OsString::from("/h"))
        })
        .unwrap();
        assert_eq!((s.agent_dir_env, s.state_dir_env_set), (None, false));
    }

    /// The re-check logs what changed, not the whole state.
    #[test]
    fn change_lines_say_only_what_changed() {
        let login = |p: P| SubscriptionLogin {
            provider: p,
            runtime_provider: "x".to_owned(),
            evidence: "e".to_owned(),
        };
        let limit = "the OpenClaw gateway's own process environment (...)".to_owned();
        let codex = Detection {
            logins: vec![login(P::OpenaiCodex)],
            not_checked: vec![],
            limits: vec![limit.clone()],
        };
        let none = Detection {
            logins: vec![],
            not_checked: vec![],
            limits: vec![limit.clone()],
        };
        assert_eq!(change_lines(&codex, &codex), Vec::<String>::new());
        // Found: its warning line only (the limit line is not repeated).
        let found = change_lines(&none, &codex);
        assert_eq!(found, [login(P::OpenaiCodex).log_line()]);
        // Cleared, though the limit line remains: said.
        let cleared = change_lines(&codex, &none);
        assert_eq!(cleared.len(), 1, "{cleared:?}");
        assert!(
            cleared[0].contains("subscription_login_warning cleared")
                && cleared[0].contains("(openai_codex)"),
            "{cleared:?}"
        );
        // One of two gone: that one.
        let both = Detection {
            logins: vec![login(P::OpenaiCodex), login(P::AnthropicClaude)],
            ..none.clone()
        };
        let one = change_lines(&both, &codex);
        assert_eq!(one.len(), 1, "{one:?}");
        assert!(
            one[0].contains("{provider=anthropic_claude} cleared"),
            "{one:?}"
        );
        // A not-checked note that cleared: never "no longer uses".
        let busy = Detection {
            not_checked: vec!["db could not be read (busy)".to_owned()],
            ..none.clone()
        };
        let came = change_lines(&none, &busy);
        assert_eq!(
            came,
            ["batonly-connector: subscription check: not checked: db could not be read (busy)"]
        );
        let went = change_lines(&busy, &none);
        assert_eq!(
            went,
            [
                "batonly-connector: subscription check: checked now (was not checked: db could not be read (busy))"
            ]
        );
        assert!(!went[0].contains("no longer"), "{went:?}");
        // Gone while something is not checked: never "cleared", but
        // could not be re-checked, with the reason; then the new reason.
        let unsure = change_lines(&codex, &busy);
        assert_eq!(unsure.len(), 2, "{unsure:?}");
        assert!(
            unsure[0].contains(
                "{provider=openai_codex} could not be re-checked (db could not be read (busy))"
            ) && unsure[0].contains("may still use")
                && !unsure[0].contains("cleared"),
            "{unsure:?}"
        );
        assert!(unsure[1].contains("not checked: db"), "{unsure:?}");
        // One of two gone, the reason already known: that one, unsure.
        let both_busy = Detection {
            logins: both.logins.clone(),
            ..busy.clone()
        };
        let codex_busy = Detection {
            logins: codex.logins.clone(),
            ..busy.clone()
        };
        let one = change_lines(&both_busy, &codex_busy);
        assert_eq!(one.len(), 1, "{one:?}");
        assert!(
            one[0].contains("{provider=anthropic_claude} could not be re-checked"),
            "{one:?}"
        );
        // A limit that went.
        let gone = change_lines(&none, &Detection::default());
        assert_eq!(gone.len(), 1, "{gone:?}");
        assert!(gone[0].contains("no longer applies"), "{gone:?}");
    }

    #[test]
    fn verbatim_windows_paths_lose_their_prefix() {
        assert_eq!(
            strip_verbatim(r"\\?\C:\Users\b\x.sqlite"),
            r"C:\Users\b\x.sqlite"
        );
        assert_eq!(
            strip_verbatim(r"\\?\UNC\server\share\x.sqlite"),
            r"\\server\share\x.sqlite"
        );
        assert_eq!(strip_verbatim(r"C:\x"), r"C:\x");
        assert_eq!(strip_verbatim("/home/b/x"), "/home/b/x");
    }
}
