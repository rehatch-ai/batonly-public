//! Signed self-update for the `batonly` command line (#19).
//!
//! The rule is the desktop updater's (docs/dev/releases.md, "Auto-update
//! pinned to the release key"): **a release is installed only if it is
//! signed by a release key whose public key ships inside the running
//! binary.** Controlling the download host isn't enough to push an update.
//!
//! The steps, each in its own module:
//!
//! 1. [`fetch`]: download the latest release's `SHA256SUMS` and
//!    `SHA256SUMS.minisig` from the public releases repository. Only
//!    `https` URLs on GitHub's release hosts, with time and size limits.
//!    Which release is "latest" depends on the [`Channel`] (#404): on
//!    `stable` it is GitHub's latest release; on `beta` it is the one the
//!    beta feed, `latest-beta.json`, names (a pointer only: the version that
//!    counts is the signed one, and the two must agree). The feed is asked
//!    for on the project's own host first, which redirects to the feed's
//!    file in the releases repository ([`fetch::fetch_feed`]); everything
//!    else comes from GitHub only.
//! 2. [`keys`]: verify the signature against the embedded keys
//!    (`scripts/release/minisign.pub` and the standby `minisign-next.pub`,
//!    compiled in by `build.rs`), refusing a key this computer has seen
//!    retired (the key floor, #263: [`ReleaseKeys::verify_release`]), and read
//!    the version and signing time from the **verified** trusted comment
//!    (`batonly vX.Y.Z <commit> timestamp:<unix seconds>`, with ` beta`
//!    before the time for a beta release, which only the beta channel
//!    accepts), with the signature file split on `\n` only, as
//!    `scripts/release/verify-release.py` does.
//! 3. [`Updater::check`]: refuse a release signed before the newest signing
//!    time already seen on this channel (the caller records it, in the data
//!    directory), or signed later than [`MAX_CLOCK_SKEW`] past this
//!    computer's clock ([`check_signing_time`], SC-07); flag one signed
//!    more than [`STALE_AFTER`] ago ([`Check::stale`]), which the command
//!    reports as a warning. Then refuse anything that isn't strictly newer
//!    than the running version: nothing at or below it is installed. Only
//!    a strictly newer release becomes a [`Pending`] update. The record
//!    only knows what this computer has seen (docs/dev/releases.md,
//!    "Auto-update pinned to the release key", SC-07): a client that has
//!    never seen a newer release can't tell it exists, and until
//!    [`STALE_AFTER`] passes it isn't told to look.
//! 4. [`Updater::fetch_binary`]: download this platform's archive, check its
//!    SHA-256 against the verified `SHA256SUMS`, and take the `batonly`
//!    binary out of it ([`archive`]: only that entry, no links, no paths
//!    outside the archive's one folder).
//! 5. [`install`]: swap the running executable atomically, keeping the
//!    previous one next to it for rollback.
//!
//! The HTTP layer is a trait ([`fetch::Transport`]), so the tests run with
//! no network and throwaway keys.

pub mod archive;
pub mod fetch;
pub mod install;
pub mod keys;
pub mod sums;

use std::fmt;
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};

pub use fetch::{BETA_FEED, FEED_HOST, Feed, HttpsTransport, Response, STABLE_FEED, Transport};
pub use install::{Installed, install};
pub use keys::{KeyChange, KeyId, ReleaseComment, ReleaseKeys, Verified};

/// The public repository releases are served from (docs/dev/releases.md).
pub const RELEASES_REPO: &str = "rehatch-ai/batonly-releases";

/// `SHA256SUMS` of the latest release. GitHub redirects this to the latest
/// release's asset (`/releases/download/vX.Y.Z/SHA256SUMS`), then to its
/// asset host.
pub const LATEST_SUMS_URL: &str =
    "https://github.com/rehatch-ai/batonly-releases/releases/latest/download/SHA256SUMS";
/// Its signature by the release key.
pub const LATEST_SIG_URL: &str =
    "https://github.com/rehatch-ai/batonly-releases/releases/latest/download/SHA256SUMS.minisig";

/// The largest beta feed ([`BETA_FEED`]) accepted (`updater.py` writes
/// about 4 KiB).
pub const MAX_FEED: u64 = 64 * 1024;

/// Where updates come from (#404). Fixed when the binary is built
/// ([`Channel::BUILT`]); `batonly update --channel` can ask the other one
/// for one run. Nothing about the channel is sent anywhere: it only picks
/// which public file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// Releases GitHub marks "latest" in the releases repository.
    Stable,
    /// The private beta: the release `latest-beta.json` names.
    Beta,
}

impl Channel {
    /// The channel this binary was built for: `BATONLY_UPDATE_CHANNEL` at
    /// build time (`build.rs`), `stable` unless it was `beta`.
    pub const BUILT: Self = if cfg!(batonly_beta_channel) {
        Self::Beta
    } else {
        Self::Stable
    };

    /// `stable` or `beta`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    /// Parse `stable` or `beta` (exactly).
    ///
    /// # Errors
    ///
    /// Anything else.
    pub fn parse(s: &str) -> Result<Self, UpdateError> {
        match s {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            _ => Err(UpdateError::BadChannel(s.to_owned())),
        }
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `SHA256SUMS` and its signature of release `v` (no redirect through
/// "latest").
#[must_use]
pub fn release_sums_urls(v: Version) -> (String, String) {
    let base = format!("https://github.com/{RELEASES_REPO}/releases/download/v{v}");
    (
        format!("{base}/SHA256SUMS"),
        format!("{base}/SHA256SUMS.minisig"),
    )
}

/// The version a beta feed (`latest-beta.json`, the desktop updater's
/// manifest) announces: its `version` field, `X.Y.Z` as `updater.py`
/// writes it. Only a pointer: the caller still requires the release's
/// signed `SHA256SUMS` to carry the same version.
///
/// # Errors
///
/// [`UpdateError::BadFeed`]: not JSON, no string `version`, or not `X.Y.Z`.
pub fn feed_version(feed: &[u8]) -> Result<Version, UpdateError> {
    let value: serde_json::Value =
        serde_json::from_slice(feed).map_err(|e| UpdateError::BadFeed(format!("not JSON: {e}")))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| UpdateError::BadFeed("no \"version\"".into()))?;
    Version::parse(version).map_err(|_| UpdateError::BadFeed(format!("version {version:?}")))
}

/// The largest `SHA256SUMS` accepted (a release lists about a dozen files).
pub const MAX_SUMS: u64 = 64 * 1024;
/// The largest `SHA256SUMS.minisig` accepted (minisign writes about 300 bytes).
pub const MAX_SIG: u64 = 4 * 1024;
/// The largest archive accepted (a universal macOS archive holds three
/// two-architecture binaries).
pub const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
/// The largest `batonly` binary accepted from an archive.
pub const MAX_BINARY: u64 = 256 * 1024 * 1024;
/// The check, and then the download, must each finish within this.
pub const TIME_LIMIT: Duration = Duration::from_mins(10);
/// A channel's latest release signed longer ago than this is reported with
/// a warning ([`Check::stale`], SC-07): releases come more often than this,
/// so an older one suggests the feed isn't the current one.
pub const STALE_AFTER: Duration = Duration::from_hours(90 * 24);
/// How far past this computer's clock a signing time may be. Anything
/// later is refused ([`check_signing_time`]): it is either a clock that is
/// wrong, or a release that would make every later one look older.
pub const MAX_CLOCK_SKEW: Duration = Duration::from_hours(24);

/// Whether a release signed at `signed_at` may be taken on a channel
/// whose newest signing time seen so far is `newest_seen`, at `now` (all
/// unix seconds, SC-07). The same signing time as the newest seen is fine
/// (the same release checked again); an earlier one is refused, and so is
/// one more than [`MAX_CLOCK_SKEW`] after `now`.
///
/// # Errors
///
/// [`UpdateError::SignedBeforeSeen`], [`UpdateError::SignedInFuture`].
pub fn check_signing_time(
    signed_at: u64,
    newest_seen: Option<u64>,
    now: u64,
) -> Result<(), UpdateError> {
    if signed_at > now.saturating_add(MAX_CLOCK_SKEW.as_secs()) {
        return Err(UpdateError::SignedInFuture { signed_at, now });
    }
    if let Some(newest) = newest_seen
        && signed_at < newest
    {
        return Err(UpdateError::SignedBeforeSeen { signed_at, newest });
    }
    Ok(())
}

/// Whether a release signed at `signed_at` was signed more than
/// [`STALE_AFTER`] before `now` (unix seconds).
#[must_use]
pub fn signed_long_ago(signed_at: u64, now: u64) -> bool {
    now.saturating_sub(signed_at) > STALE_AFTER.as_secs()
}

/// Seconds since the Unix epoch by this computer's clock (0 for a clock
/// set before 1970, against which every release is refused as signed in
/// the future).
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A unix time as `YYYY-MM-DD` (UTC), for messages.
#[must_use]
pub fn utc_date(unix: u64) -> String {
    // Howard Hinnant's days-to-civil algorithm.
    let z = unix / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Why an update was refused or failed. The messages are for the user.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// This build has no release key to verify with.
    #[error(
        "this build has no release public key (scripts/release/minisign.pub was missing when it was built), so it can't verify updates; download a release by hand and check it as docs/dev/releases.md describes"
    )]
    NoKey,
    /// An embedded key doesn't parse (a build problem).
    #[error("the embedded release key is malformed: {0}")]
    BadKey(String),
    /// A URL outside the allowed hosts, not `https`, or malformed.
    #[error("refusing URL {url}: {why}")]
    Url {
        /// The URL, as given.
        url: String,
        /// What is wrong with it.
        why: String,
    },
    /// A network or HTTP failure.
    #[error("{0}")]
    Network(String),
    /// A download over its size limit.
    #[error("{what} is larger than the {limit}-byte limit")]
    TooLarge {
        /// What was being downloaded.
        what: String,
        /// The limit.
        limit: u64,
    },
    /// The time limit ran out.
    #[error("the update took longer than {} s; try again", TIME_LIMIT.as_secs())]
    Timeout,
    /// `SHA256SUMS.minisig` doesn't verify, or isn't a well-formed signature.
    #[error("the release's signature is not valid: {0}")]
    BadSignature(String),
    /// The release's signature names a key this computer has seen retired
    /// (the key floor, #263): a release signed by the standby key was
    /// verified here before. Refused before any verification: whatever the
    /// signature is, it isn't taken. Code `update_key_retired`.
    #[error(
        "the release offered names a retired key (key ID {0}): this computer has already seen a release signed by Batonly's next release key, so it no longer trusts the key that signed this release. Not using it. Don't install it by hand; this isn't expected after a key change, so report it"
    )]
    RetiredKey(KeyId),
    /// The release is signed by a key this build doesn't embed: it missed
    /// a key rotation, or the release isn't Batonly's (#263). Code
    /// `update_key_unknown`.
    #[error(
        "the release offered is signed by a key this build doesn't trust (key ID {signer}; this build trusts {trusted}). If Batonly has announced a new release key, this build missed the change and can't update itself: download the current release from https://github.com/{repo}/releases, verify its SHA256SUMS against the full public key published on https://batonly.ai and in the README at https://github.com/rehatch-ai/batonly-public (`minisign -Vm SHA256SUMS -P <key>`, then `sha256sum -c SHA256SUMS --ignore-missing`), and reinstall. A key ID alone doesn't identify a key. Otherwise, report it",
        repo = RELEASES_REPO
    )]
    KeyUnknown {
        /// The key ID the signature names (not verified: there is no key
        /// to verify it with).
        signer: KeyId,
        /// This build's key IDs, worded (`A (current) and B (standby)`).
        trusted: String,
    },
    /// The verified trusted comment isn't `batonly vX.Y.Z <commit>
    /// timestamp:<unix seconds>`, or the same with ` beta` before the time
    /// on the beta channel.
    #[error(
        "the release's signed comment isn't `batonly vX.Y.Z <commit>[ beta] timestamp:<unix seconds>`: {0:?}"
    )]
    BadComment(String),
    /// The release was signed before the newest release already seen on
    /// this channel (SC-07): not taken, whatever its version.
    #[error(
        "the release offered was signed on {}, before the newest release this computer has already seen on this channel (signed {}); not using it. Try again later; if it persists, report it",
        utc_date(*signed_at),
        utc_date(*newest)
    )]
    SignedBeforeSeen {
        /// Its signing time, unix seconds.
        signed_at: u64,
        /// The newest signing time recorded for the channel.
        newest: u64,
    },
    /// The release's signing time is later than this computer's clock
    /// allows ([`MAX_CLOCK_SKEW`], SC-07).
    #[error(
        "the release offered was signed on {}, later than this computer's clock allows (it says {}); check the system clock",
        utc_date(*signed_at),
        utc_date(*now)
    )]
    SignedInFuture {
        /// Its signing time, unix seconds.
        signed_at: u64,
        /// This computer's time, unix seconds.
        now: u64,
    },
    /// The stable channel was served a release signed as a beta (#404): not
    /// installed, whatever GitHub marks as latest.
    #[error(
        "the release offered as stable ({0}) is signed as a beta; the stable channel doesn't install betas"
    )]
    BetaOnStable(Version),
    /// `SHA256SUMS` is malformed, or lacks this platform's archive.
    #[error("SHA256SUMS: {0}")]
    BadSums(String),
    /// A channel name isn't `stable` or `beta`.
    #[error("{0:?} isn't an update channel (stable or beta)")]
    BadChannel(String),
    /// The beta feed is malformed, or names another release than the one
    /// its signed `SHA256SUMS` is for.
    #[error("the beta feed (latest-beta.json): {0}")]
    BadFeed(String),
    /// The release is signed by this build's standby key, which verified,
    /// but a later check refused it (`refused`, the message shown). The
    /// signature still proves the rotation: the caller records
    /// [`KeyChange::retired`] as retired, and the release stays refused
    /// (#263). Its code is `refused`'s.
    #[error("{refused}")]
    KeyChanged {
        /// The rotation the verified signature proves.
        change: KeyChange,
        /// Why the release itself is refused.
        refused: Box<UpdateError>,
    },
    /// A version string isn't `X.Y.Z`.
    #[error("{0:?} isn't a version (X.Y.Z)")]
    BadVersion(String),
    /// The archive's SHA-256 isn't the one `SHA256SUMS` lists.
    #[error("{0}: the SHA-256 doesn't match the signed SHA256SUMS; not installing it")]
    HashMismatch(String),
    /// The archive holds something it shouldn't.
    #[error("the archive is not a well-formed Batonly release: {0}")]
    BadArchive(String),
    /// There is no release archive for this platform.
    #[error("there is no Batonly release for {0} yet")]
    Unsupported(String),
    /// Replacing the executable failed.
    #[error("{0}")]
    Install(String),
}

impl UpdateError {
    /// The error's code in the app contract (docs/dev/ui-contract.md), for
    /// the errors that have one of their own: `update_key_retired` and
    /// `update_key_unknown` (#263). The command line adds it to `--json`
    /// output; the desktop app words it.
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::RetiredKey(_) => Some("update_key_retired"),
            Self::KeyUnknown { .. } => Some("update_key_unknown"),
            Self::KeyChanged { refused, .. } => refused.code(),
            _ => None,
        }
    }

    /// The key change a refused release still proves
    /// ([`Self::KeyChanged`]), for the caller to record.
    #[must_use]
    pub const fn key_change(&self) -> Option<KeyChange> {
        match self {
            Self::KeyChanged { change, .. } => Some(*change),
            _ => None,
        }
    }

    /// The refusal itself: [`Self::KeyChanged`]'s `refused`, else this.
    #[must_use]
    pub fn refusal(&self) -> &Self {
        match self {
            Self::KeyChanged { refused, .. } => refused.refusal(),
            _ => self,
        }
    }
}

/// A release version, `X.Y.Z` with numbers only (release tags are `vX.Y.Z`,
/// beta tags too: `v0.9.N`). Ordered numerically field by field, as semver
/// orders versions without a pre-release part: `0.9.10 > 0.9.9`,
/// `1.0.0 > 0.9.N`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// X.
    pub major: u64,
    /// Y.
    pub minor: u64,
    /// Z.
    pub patch: u64,
}

impl Version {
    /// Parse `X.Y.Z`: three decimal numbers, no sign, no leading zeros, no
    /// suffix.
    ///
    /// # Errors
    ///
    /// Anything else.
    pub fn parse(s: &str) -> Result<Self, UpdateError> {
        let bad = || UpdateError::BadVersion(s.to_owned());
        let mut parts = s.split('.');
        let mut next = || -> Result<u64, UpdateError> {
            let p = parts.next().ok_or_else(bad)?;
            let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
            if !digits || (p.len() > 1 && p.starts_with('0')) || p.len() > 9 {
                return Err(bad());
            }
            p.parse().map_err(|_| bad())
        };
        let v = Self {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The release platform this binary updates from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// The archive's platform name, as in `batonly-<v>-<platform>.tar.gz`.
    pub platform: &'static str,
    /// The binary's file name inside the archive.
    pub exe: &'static str,
    /// A `.zip` (Windows) rather than a `.tar.gz`.
    pub zip: bool,
}

impl Target {
    /// macOS (universal).
    pub const MACOS: Self = Self {
        platform: "macos-universal",
        exe: "batonly",
        zip: false,
    };
    /// Linux `x86_64`.
    pub const LINUX_X86_64: Self = Self {
        platform: "linux-x86_64",
        exe: "batonly",
        zip: false,
    };
    /// Windows `x86_64`.
    pub const WINDOWS_X86_64: Self = Self {
        platform: "windows-x86_64",
        exe: "batonly.exe",
        zip: true,
    };

    /// The running platform's.
    ///
    /// # Errors
    ///
    /// No release is built for it (docs/dev/releases.md, "What a release
    /// contains").
    pub fn current() -> Result<Self, UpdateError> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", _) => Ok(Self::MACOS),
            ("linux", "x86_64") => Ok(Self::LINUX_X86_64),
            ("windows", "x86_64") => Ok(Self::WINDOWS_X86_64),
            (os, arch) => Err(UpdateError::Unsupported(format!("{os} {arch}"))),
        }
    }

    /// The archive's name for version `v`.
    #[must_use]
    pub fn archive_name(&self, v: Version) -> String {
        let ext = if self.zip { "zip" } else { "tar.gz" };
        format!("batonly-{v}-{}.{ext}", self.platform)
    }

    /// The archive's one folder for version `v`.
    #[must_use]
    pub fn archive_root(&self, v: Version) -> String {
        format!("batonly-{v}-{}", self.platform)
    }
}

/// What the release server offers, after the signature checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The channel that was checked.
    pub channel: Channel,
    /// The running version.
    pub current: Version,
    /// The channel's latest release's version, from the verified trusted
    /// comment.
    pub latest: Version,
    /// The commit the release was built from, from the same comment.
    pub commit: String,
    /// When `latest` was signed (unix seconds), from the same comment; not
    /// before the newest signing time seen on the channel (SC-07). The
    /// caller records it as the new newest.
    pub signed_at: u64,
    /// The signed comment carries the `beta` marker. The caller records
    /// `signed_at` in the `beta` record when it does, else in the `stable`
    /// one, on either channel (SC-07).
    pub beta_signed: bool,
    /// `latest` was signed more than [`STALE_AFTER`] ago: worth a warning.
    pub stale: bool,
    /// The embedded key that signed `latest`'s `SHA256SUMS`.
    pub signed_by: KeyId,
    /// Set when `latest` is signed by the standby key and this build's
    /// current key wasn't retired yet (#263): the caller records
    /// [`KeyChange::retired`] in the retired list and tells the user the
    /// release key changed.
    pub key_change: Option<KeyChange>,
    /// Set only when `latest` is strictly newer than `current`.
    pub pending: Option<Pending>,
}

/// A verified, strictly newer release for this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Its version.
    pub version: Version,
    /// The archive's file name.
    pub archive: String,
    /// The archive's SHA-256 (lowercase hex), from the verified `SHA256SUMS`.
    pub sha256: String,
    /// Where the archive is downloaded from.
    pub url: String,
}

/// Checks for and downloads updates.
pub struct Updater<'a, T: Transport> {
    transport: &'a T,
    keys: &'a ReleaseKeys,
    current: Version,
    target: Target,
    channel: Channel,
    newest_seen: Option<u64>,
    retired: Vec<KeyId>,
}

impl<'a, T: Transport> Updater<'a, T> {
    /// An updater for a binary at `current` on `target`, following
    /// `channel`, whose newest release signing time seen so far on that
    /// channel is `newest_seen` (unix seconds; `None` before the first
    /// check), and whose computer has seen the release keys `retired`
    /// retired (`update-seen.json`, the key floor, #263: a release signed by
    /// one is refused; [`ReleaseKeys::verify_release`]). [`Self::check`] and [`Self::fetch_binary`] each get
    /// [`TIME_LIMIT`] from when they start (a confirmation prompt may sit
    /// between them).
    #[must_use]
    pub fn new(
        transport: &'a T,
        keys: &'a ReleaseKeys,
        current: Version,
        target: Target,
        channel: Channel,
        newest_seen: Option<u64>,
        retired: Vec<KeyId>,
    ) -> Self {
        Self {
            transport,
            keys,
            current,
            target,
            channel,
            newest_seen,
            retired,
        }
    }

    /// Fetch and verify the channel's latest release's `SHA256SUMS`, by
    /// this computer's clock ([`Self::check_at`]).
    ///
    /// # Errors
    ///
    /// As [`Self::check_at`].
    pub fn check(&self) -> Result<Check, UpdateError> {
        self.check_at(unix_now())
    }

    /// Fetch and verify the channel's latest release's `SHA256SUMS`, at
    /// `now` (unix seconds).
    ///
    /// Switching channels never downgrades: a `beta` build asked to follow
    /// `stable` while the latest stable release is older than it gets no
    /// [`Pending`] and stays where it is until `stable` passes it.
    ///
    /// # Errors
    ///
    /// A download fails, the beta feed is malformed or names another
    /// release than the signed one, the signature is by a retired key or
    /// one this build doesn't embed, or doesn't verify, the signed comment or `SHA256SUMS` is malformed, the
    /// signing time is refused ([`check_signing_time`]), or a newer release
    /// has no archive for this platform. Any of the refusals after a
    /// signature by the standby key verified comes as
    /// [`UpdateError::KeyChanged`], which carries the key change: the
    /// caller records it, and the release stays refused.
    pub fn check_at(&self, now: u64) -> Result<Check, UpdateError> {
        let deadline = Instant::now() + TIME_LIMIT;
        let (sums_url, sig_url, announced) = match self.channel {
            Channel::Stable => (LATEST_SUMS_URL.to_owned(), LATEST_SIG_URL.to_owned(), None),
            Channel::Beta => {
                let feed = fetch::fetch_feed(
                    self.transport,
                    BETA_FEED,
                    MAX_FEED,
                    deadline,
                    "latest-beta.json",
                )?;
                let v = feed_version(&feed)?;
                let (sums, sig) = release_sums_urls(v);
                (sums, sig, Some(v))
            }
        };
        let sums = fetch::fetch(self.transport, &sums_url, MAX_SUMS, deadline, "SHA256SUMS")?;
        let sig = fetch::fetch(
            self.transport,
            &sig_url,
            MAX_SIG,
            deadline,
            "SHA256SUMS.minisig",
        )?;
        let verified = self.keys.verify_release(&sums, &sig, &self.retired)?;
        let key_change = verified.key_change;
        // A standby signature that verified proves the rotation whatever
        // the rest of the release says: a refusal below still carries the
        // key change, so the caller records it (#263, review F1).
        self.check_verified(verified, announced, &sums, now)
            .map_err(|refused| match key_change {
                Some(change) => UpdateError::KeyChanged {
                    change,
                    refused: Box::new(refused),
                },
                None => refused,
            })
    }

    /// The checks of [`Self::check_at`] after the signature verified.
    fn check_verified(
        &self,
        verified: Verified,
        announced: Option<Version>,
        sums: &[u8],
        now: u64,
    ) -> Result<Check, UpdateError> {
        let Verified {
            comment,
            signer: signed_by,
            key_change,
        } = verified;
        let ReleaseComment {
            version: latest,
            commit,
            signed_at,
            beta: beta_signed,
        } = keys::parse_release_comment(&comment, self.channel)?;
        if let Some(announced) = announced
            && announced != latest
        {
            return Err(UpdateError::BadFeed(format!(
                "it names {announced}, but that release's signed SHA256SUMS is for {latest}"
            )));
        }
        // Whatever the version: an older signing time is refused even for a
        // release that would be "up to date" (SC-07).
        check_signing_time(signed_at, self.newest_seen, now)?;
        // Parsed only after the signature checked out.
        let listed = sums::parse(sums)?;
        let mut check = Check {
            channel: self.channel,
            current: self.current,
            latest,
            commit,
            signed_at,
            beta_signed,
            stale: signed_long_ago(signed_at, now),
            signed_by,
            key_change,
            pending: None,
        };
        // Strictly newer only: nothing at or below the running version
        // (an older release is a downgrade, the same one served again).
        if latest <= self.current {
            return Ok(check);
        }
        let archive = self.target.archive_name(latest);
        let sha256 = listed
            .get(&archive)
            .cloned()
            .ok_or_else(|| UpdateError::BadSums(format!("release {latest} lists no {archive}")))?;
        check.pending = Some(Pending {
            url: format!(
                "https://github.com/{RELEASES_REPO}/releases/download/v{latest}/{archive}"
            ),
            version: latest,
            archive,
            sha256,
        });
        Ok(check)
    }

    /// Download the pending release's archive, check its hash and return
    /// the `batonly` binary in it.
    ///
    /// # Errors
    ///
    /// The download fails, its SHA-256 isn't the signed one, or the archive
    /// isn't exactly what a release holds.
    pub fn fetch_binary(&self, pending: &Pending) -> Result<Vec<u8>, UpdateError> {
        if pending.version <= self.current {
            // Pending is only built for a newer release; never install one
            // that isn't.
            return Err(UpdateError::Install(format!(
                "{} isn't newer than the running {}",
                pending.version, self.current
            )));
        }
        let deadline = Instant::now() + TIME_LIMIT;
        let data = fetch::fetch(
            self.transport,
            &pending.url,
            MAX_ARCHIVE,
            deadline,
            &pending.archive,
        )?;
        if hex(&Sha256::digest(&data)) != pending.sha256 {
            return Err(UpdateError::HashMismatch(pending.archive.clone()));
        }
        let root = self.target.archive_root(pending.version);
        archive::extract(&data, self.target.zip, &root, self.target.exe, MAX_BINARY)
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

#[cfg(test)]
mod tests;
