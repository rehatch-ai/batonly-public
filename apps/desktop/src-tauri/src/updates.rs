//! Updates (#19): the app checks the public releases repo for a newer
//! version and installs it only if it's signed by a release key built into
//! this app (`docs/dev/releases.md` § Auto-update pinned to the release key).
//!
//! The keys are the set `batonly update` trusts ([`ReleaseKeys`], embedded
//! by `crates/batonly-update/build.rs`): `scripts/release/minisign.pub`,
//! and the standby `minisign-next.pub` when the repository has one (#263).
//! A build without `minisign.pub` (development, or before the owner has
//! made the release key) has no updater at all. Either key may sign; the
//! same trust rules as the command line apply ([`ReleaseKeys::trusted_signer`]):
//! a key this computer has seen retired (`update-seen.json`, the key floor)
//! is refused, and so is one this build doesn't embed; a package signed by
//! the standby key retires the current one here. The tauri updater plugin
//! takes one key, so the app finds the key that signed an update first and
//! gives the plugin that key at run time ([`Updaters`]); after the
//! download the app verifies the package against the key set itself as
//! well ([`verified_package`]).
//!
//! The signing time (SC-07): each package signature's trusted comment
//! carries `timestamp:<unix seconds>`. An update signed before the newest
//! signing time already seen on this build's channel is refused, and so is
//! one signed more than a day past this computer's clock
//! ([`batonly_update::check_signing_time`], the command line's rule). The
//! newest time is kept in the data directory's `update-seen.json`, the
//! record `batonly update` keeps, through the same writer ([`Trust::load`],
//! [`remember`]). `tauri.conf.json` sets
//! `requireSignedVersion`: the signature's trusted comment must name the
//! version the manifest announces, so a validly signed old package can't be
//! served as a newer one. The updater also installs only versions newer than
//! this one.
//!
//! The manifest comes from the build's update channel (#404),
//! `BATONLY_UPDATE_CHANNEL` at build time (`build.rs`): `latest.json` on
//! `stable`, `latest-beta.json` on `beta` ([`feed`]). It is fixed in the
//! binary; nothing the web view sends can change it, and nothing about the
//! install is sent with the check.
//!
//! Each manifest is asked for in two places, in order ([`endpoints`]): on
//! the project's own host (`releases.batonly.ai`), which answers with a
//! redirect to the file in the releases repository, and then, should that
//! give nothing, at that file on GitHub directly (kept for one release).
//! The project's host is asked for the manifest only: its redirect is
//! followed only to that channel's file in the releases repository
//! ([`fetch::feed_redirect_allowed`]), and packages still come only from
//! the releases repository ([`PACKAGE_PREFIX`]) and must still verify. So
//! whoever controls that host can serve another manifest or none, as
//! whoever controls the releases repository already can, and nothing more.
//!
//! The manifest isn't signed, so the feed alone doesn't keep a stable app
//! off a beta: whoever can change `latest.json` could point it at a signed
//! beta package. The package's signature names its channel instead: a beta
//! is signed with `channel:beta` in the trusted comment, and a stable build
//! refuses it ([`signed_channel_ok`]; docs/dev/releases.md, "Update
//! channels").
//!
//! Both downloads have a size limit of this app's own ([`fetch`]): the app
//! fetches the manifest and the package itself, refusing more than
//! [`fetch::MANIFEST_MAX`] and [`fetch::PACKAGE_MAX`] bytes while they
//! arrive, and hands the bytes to the plugin, which picks the platform's
//! entry and compares versions (`Updater::restore_update`) and verifies and
//! installs (`Update::install`). The plugin makes no request of its own.

use batonly_core::types::Timestamp;
use batonly_relay_client::device_dir::DataDir;
use batonly_update::fetch::{BETA_FEED, FEED_HOST_LIMIT, Feed, STABLE_FEED};
use batonly_update::{KeyChange, KeyId, ReleaseKeys};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};
use tauri_plugin_updater::UpdaterExt;

pub mod fetch;
mod package_install;
pub mod unfinished;

use fetch::{FetchError, What};

/// Why a check or an install gave nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    /// The manifest or the package is larger than this app accepts; none
    /// of it was used. `update_too_large` in docs/dev/ui-contract.md § 0.3.
    #[error("the update {what} is larger than this app accepts ({limit} bytes); ignored")]
    TooLarge {
        /// `manifest` or `package`.
        what: &'static str,
        /// The limit it passed, in bytes.
        limit: u64,
    },
    /// An install is already under way; this call did nothing.
    /// `update_install_running` in docs/dev/ui-contract.md § 0.3.
    #[error("an update is already being installed")]
    InstallRunning,
    /// The update is signed by a release key this computer has seen
    /// retired (the key floor, #263): a release signed by the standby key
    /// was seen here before. `update_key_retired`, the command line's code.
    #[error(
        "the update is signed by a retired release key (key ID {key_id}): this computer has already seen a release signed by Batonly's next release key; ignored. Don't install it by hand; report it"
    )]
    KeyRetired {
        /// The key ID the signature names.
        key_id: String,
    },
    /// The update is signed by a key this build doesn't embed: it missed a
    /// key rotation, or the update isn't Batonly's (#263).
    /// `update_key_unknown`, the command line's code.
    #[error(
        "the update is signed by a key this app doesn't trust (key ID {key_id}); ignored. If Batonly has announced a new release key, this app missed the change: download the current version from {DOWNLOAD_URL} and install it over this one"
    )]
    KeyUnknown {
        /// The key ID the signature names (not verified: there is no key
        /// to verify it with).
        key_id: String,
    },
    /// The update was signed before the newest update already seen on this
    /// build's channel (SC-07): an older update served again. Ignored,
    /// whatever its version. `update_signed_before_seen`.
    #[error(
        "the update was signed on {}, before the newest update this computer has already seen on this channel (signed {}); ignored",
        batonly_update::utc_date(*signed_at),
        batonly_update::utc_date(*newest)
    )]
    SignedBeforeSeen {
        /// Its signing time, unix seconds.
        signed_at: u64,
        /// The newest signing time recorded for the channel.
        newest: u64,
    },
    /// The update's signing time is more than a day past this computer's
    /// clock (SC-07). `update_signed_in_future`.
    #[error(
        "the update was signed on {}, later than this computer's clock allows (it says {}); check the system clock",
        batonly_update::utc_date(*signed_at),
        batonly_update::utc_date(*now)
    )]
    SignedInFuture {
        /// Its signing time, unix seconds.
        signed_at: u64,
        /// This computer's time, unix seconds.
        now: u64,
    },
    /// A manifest or signature this app refuses because of what it says
    /// (not because the network failed): the signature isn't the release
    /// key's, the version or channel it signs isn't the one announced or
    /// the build's, the package is outside the releases repository, or
    /// the manifest has no entry for this platform. `code` is one of the
    /// `REFUSED_*` constants (#878); `text` is the words for the log.
    #[error("{text}")]
    Refused {
        /// The stable code in the app contract.
        code: &'static str,
        /// What was refused, in words.
        text: String,
    },
    /// Anything else, in words.
    #[error("{0}")]
    Other(String),
}

/// The signature's trusted comment isn't signed by the release key it
/// names (an edited comment). `update_signature_invalid`.
pub const REFUSED_SIGNATURE: &str = "update_signature_invalid";
/// The version the manifest announces isn't the one the signature signs
/// (or the signature names none). `update_version_mismatch`.
pub const REFUSED_VERSION: &str = "update_version_mismatch";
/// The signature signs another channel than this build's.
/// `update_wrong_channel`.
pub const REFUSED_CHANNEL: &str = "update_wrong_channel";
/// The package is not under the releases repository.
/// `update_outside_repository`.
pub const REFUSED_OUTSIDE: &str = "update_outside_repository";
/// The manifest has no entry for this platform. `update_no_platform_entry`.
pub const REFUSED_NO_PLATFORM: &str = "update_no_platform_entry";

impl UpdateError {
    /// A refusal with code `code` and `text`.
    fn refused(code: &'static str, text: impl Into<String>) -> Self {
        Self::Refused {
            code,
            text: text.into(),
        }
    }
}

/// Where a build that missed a key change gets the current version: the
/// download page the app links to (`src/lib/site.ts` `DOWNLOAD_URL`).
pub const DOWNLOAD_URL: &str = "https://batonly.ai/download";

impl UpdateError {
    /// The error's code in the app contract (docs/dev/ui-contract.md
    /// § 0.3), for the ones that have one.
    #[must_use]
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::TooLarge { .. } => Some("update_too_large"),
            Self::InstallRunning => Some("update_install_running"),
            Self::KeyRetired { .. } => Some("update_key_retired"),
            Self::KeyUnknown { .. } => Some("update_key_unknown"),
            Self::SignedBeforeSeen { .. } => Some("update_signed_before_seen"),
            Self::SignedInFuture { .. } => Some("update_signed_in_future"),
            Self::Refused { code, .. } => Some(code),
            Self::Other(_) => None,
        }
    }
}

impl From<batonly_update::UpdateError> for UpdateError {
    /// The command line's refusals, as this app's: the key rules and the
    /// signing-time rules keep their codes, the rest is text.
    fn from(e: batonly_update::UpdateError) -> Self {
        use batonly_update::UpdateError as Cli;
        match e.refusal() {
            Cli::RetiredKey(id) => Self::KeyRetired {
                key_id: id.to_string(),
            },
            Cli::KeyUnknown { signer, .. } => Self::KeyUnknown {
                key_id: signer.to_string(),
            },
            Cli::SignedBeforeSeen { signed_at, newest } => Self::SignedBeforeSeen {
                signed_at: *signed_at,
                newest: *newest,
            },
            Cli::SignedInFuture { signed_at, now } => Self::SignedInFuture {
                signed_at: *signed_at,
                now: *now,
            },
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<String> for UpdateError {
    fn from(text: String) -> Self {
        Self::Other(text)
    }
}

impl From<FetchError> for UpdateError {
    fn from(e: FetchError) -> Self {
        match e {
            FetchError::TooLarge { what, limit } => Self::TooLarge {
                what: what.as_str(),
                limit,
            },
            e => Self::Other(e.to_string()),
        }
    }
}

/// The release keys built into this app ([`ReleaseKeys::embedded`]), or
/// `None` for a build without `minisign.pub`: it has no updater.
#[must_use]
pub fn release_keys() -> Option<&'static ReleaseKeys> {
    static KEYS: std::sync::OnceLock<Option<ReleaseKeys>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| ReleaseKeys::embedded().ok()).as_ref()
}

/// Key `id` of `keys` as the updater plugin takes a key: base64 of its
/// `minisign.pub` file. Public key material only.
fn plugin_key(keys: &ReleaseKeys, id: KeyId) -> Option<String> {
    use base64::Engine as _;
    keys.public_key_file(id)
        .map(|file| base64::engine::general_purpose::STANDARD.encode(file))
}

/// The updater plugin, or `None` for a build without release keys. It is
/// registered with the current key; each check and install gives it the
/// key that signed the update instead ([`Updaters`]).
#[must_use]
pub fn plugin<R: Runtime>() -> Option<tauri::plugin::TauriPlugin<R, tauri_plugin_updater::Config>> {
    let keys = release_keys()?;
    let key = plugin_key(keys, keys.current())?;
    Some(tauri_plugin_updater::Builder::new().pubkey(key).build())
}

/// Which builds this app updates to (#404).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The releases repository's latest release (`latest.json`).
    Stable,
    /// The private beta (`latest-beta.json`).
    Beta,
}

impl Channel {
    /// This build's channel: `BATONLY_UPDATE_CHANNEL` when it was built,
    /// `stable` unless that was `beta`.
    pub const BUILT: Self = if cfg!(batonly_beta_channel) {
        Self::Beta
    } else {
        Self::Stable
    };

    /// `stable` or `beta`, as `app_info.update_channel` reports it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// The manifest of `channel`, as the command line knows it too
/// (`batonly_update::fetch`), so both read the same files under the same
/// rules.
///
/// Stable: an asset of the releases repository's latest release. Beta: the
/// only asset of the releases repository's `beta` release, a fixed tag
/// that is never GitHub's "latest", replaced on each beta publish
/// (docs/dev/releases.md, "Update channels").
#[must_use]
pub const fn feed(channel: Channel) -> Feed {
    match channel {
        Channel::Stable => STABLE_FEED,
        Channel::Beta => BETA_FEED,
    }
}

/// What the release scripts look for in the compiled app to learn the
/// channel it was built for: `scripts/release/build-desktop.sh` before it
/// bundles, `scripts/release/verify-release.py` in the macOS update package
/// and the `.deb` before a release is published. A build carries its own
/// channel's marker and not the other one's.
///
/// Two definitions, chosen by `cfg`, so the other channel's string is never
/// compiled in at all.
#[cfg(batonly_beta_channel)]
pub const BUILD_MARKER: &str = "batonly-update-channel:beta";
/// The stable build's marker; see the beta definition above.
#[cfg(not(batonly_beta_channel))]
pub const BUILD_MARKER: &str = "batonly-update-channel:stable";

/// Keeps [`BUILD_MARKER`] in the binary: nothing else reads it, and an
/// unused string would be optimized away. Called once when the app starts.
/// If it were dropped all the same, the release would stop (the scripts
/// require the marker), not ship unchecked.
pub fn keep_build_marker() {
    let _marker = std::hint::black_box(BUILD_MARKER);
}

/// Where the manifest of `channel` is asked for, in order: on the
/// project's own host, then at the file in the releases repository it
/// redirects to (the fallback, kept for one release; the stable pair is
/// also the endpoints in `tauri.conf.json`). Fixed public files, with no
/// query and no `{{…}}` variables, so the check says nothing about this
/// install.
#[must_use]
pub const fn endpoints(channel: Channel) -> [&'static str; 2] {
    feed(channel).urls()
}

/// Where update packages may come from: the public releases repository.
/// `latest.json` is not trusted to name another host (the signature would
/// still be checked, but only after a download of any size from anywhere).
pub const PACKAGE_PREFIX: &str =
    "https://github.com/rehatch-ai/batonly-releases/releases/download/";

/// How long the update check may take.
const TIMEOUT: std::time::Duration = std::time::Duration::from_mins(10);
/// How long a download may go without receiving anything.
const STALL: std::time::Duration = std::time::Duration::from_mins(1);
/// How long the package's download may take in all. Generous: the largest
/// package (about 100 MiB) at 20 KiB/s still arrives in time. It keeps a
/// server that sends a byte now and then (never a [`STALL`]) from holding
/// an install open, and up to [`fetch::PACKAGE_MAX`] bytes in memory,
/// indefinitely.
const PACKAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(2);

/// The endpoints the check asks, and [`updater`] gives the plugin: only
/// the build's channel's manifest, never the configuration's endpoints.
fn channel_endpoints() -> Result<Vec<tauri::Url>, String> {
    endpoints(Channel::BUILT)
        .into_iter()
        .map(|url| tauri::Url::parse(url).map_err(|e| e.to_string()))
        .collect()
}

/// One place the check asks for the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    /// The manifest's URL.
    url: tauri::Url,
    /// On the project's own host (a feed's URL there, [`Feed::at`]): how
    /// long it may take to answer, as the command line gives it
    /// ([`FEED_HOST_LIMIT`]). Anything from it but an update this build may
    /// install that is newer is passed over for the next endpoint, if there
    /// is one (docs/dev/releases.md, "The feed host", rule 2).
    /// `None` for the releases repository.
    feed_host: Option<std::time::Duration>,
}

impl Endpoint {
    /// `url`, marked as on the project's host if it is a feed's URL there.
    fn of(url: tauri::Url) -> Self {
        let feed_host = Feed::at(url.as_str()).map(|_| FEED_HOST_LIMIT.min(TIMEOUT));
        Self { url, feed_host }
    }
}

/// [`channel_endpoints`], as the check asks them.
fn check_endpoints() -> Result<Vec<Endpoint>, String> {
    Ok(channel_endpoints()?.into_iter().map(Endpoint::of).collect())
}

/// The plugin's updaters, one for each embedded key: each reads a manifest
/// this app fetched, and verifies and installs a package this app fetched
/// against its key only.
///
/// tauri-plugin-updater 2.14 verifies against one key, the one its updater
/// was built with (`UpdaterBuilder::pubkey`, which replaces the
/// configuration's at run time). So there is an updater per key here; the
/// first (the current key's) reads the manifest, and once [`installable`]
/// knows which embedded key signed the update, the update is read again by
/// that key's updater ([`rebind`]), so the plugin's own verification at
/// install is against the key that signed it. The plugin isn't forked.
///
/// One more updater, the probe, takes the platform's entry of any manifest
/// whatever its version (`version_comparator` always true): the plugin
/// returns no update, so no signature, for a manifest that offers nothing
/// newer, and the app has to see that signature to floor-check it as the
/// command line does (#855).
struct Updaters {
    /// One updater per embedded key, the current key's first.
    keys: Vec<(KeyId, tauri_plugin_updater::Updater)>,
    /// Reads the signature of a manifest that offers nothing newer.
    probe: tauri_plugin_updater::Updater,
}

impl Updaters {
    /// The current key's updater, which reads manifests.
    fn reader(&self) -> Result<&tauri_plugin_updater::Updater, UpdateError> {
        self.keys
            .first()
            .map(|(_, updater)| updater)
            .ok_or_else(|| UpdateError::Other("This build has no updater.".into()))
    }

    /// Key `id`'s updater.
    fn of(&self, id: KeyId) -> Option<&tauri_plugin_updater::Updater> {
        self.keys
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, updater)| updater)
    }
}

/// [`Updaters`] for `keys`, each built by `build` from the plugin's builder
/// with its key set.
fn updaters_with<R: Runtime>(
    app: &AppHandle<R>,
    keys: &ReleaseKeys,
    build: impl Fn(
        tauri_plugin_updater::UpdaterBuilder,
    ) -> Result<tauri_plugin_updater::UpdaterBuilder, String>,
) -> Result<Updaters, String> {
    let readers = keys
        .ids()
        .into_iter()
        .map(|id| {
            let key = plugin_key(keys, id).ok_or("a release key without its file")?;
            let updater = build(app.updater_builder().pubkey(key))?
                .build()
                .map_err(|e| e.to_string())?;
            Ok((id, updater))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let first = readers.first().map(|(id, _)| *id).ok_or("no release key")?;
    let key = plugin_key(keys, first).ok_or("a release key without its file")?;
    // The probe never verifies a package; its key is only the builder's need.
    let probe = build(
        app.updater_builder()
            .pubkey(key)
            .version_comparator(|_, _| true),
    )?
    .build()
    .map_err(|e| e.to_string())?;
    Ok(Updaters {
        keys: readers,
        probe,
    })
}

/// The app's [`Updaters`]. They are still given the build's channel's
/// endpoints, not the configuration's, though nothing here asks them to
/// fetch.
fn updaters<R: Runtime>(app: &AppHandle<R>, keys: &ReleaseKeys) -> Result<Updaters, String> {
    let endpoints = channel_endpoints()?;
    updaters_with(app, keys, |builder| {
        builder
            .endpoints(endpoints.clone())
            .map_err(|e| e.to_string())
    })
}

/// The check's error when no endpoint had a manifest (each answered with a
/// status other than `200`): what the plugin's check says then
/// (`Error::ReleaseNotFound`).
const NO_MANIFEST: &str = "Could not fetch a valid release JSON from the remote";

/// The client for the manifest: each request within [`TIMEOUT`], and
/// redirects only where a manifest's may go.
fn manifest_client() -> Result<reqwest::Client, String> {
    fetch::feed_client(TIMEOUT, STALL)
}

/// The client for the package: it gives up when no bytes arrive for
/// [`STALL`], and after [`PACKAGE_TIMEOUT`] in all, long enough for a
/// large download on a slow link.
fn package_client() -> Result<reqwest::Client, String> {
    fetch::package_client(PACKAGE_TIMEOUT, STALL)
}

/// What a check trusts: the embedded keys, and what this computer has seen
/// (`update-seen.json`): the newest signing time on the build's channel
/// and the release keys seen retired. And, once the check ran, the key
/// change it proved, for [`remember`] to record.
struct Trust<'a> {
    /// The release keys built into the app.
    keys: &'a ReleaseKeys,
    /// The newest signing time seen on the build's channel, unix seconds.
    newest_seen: Option<u64>,
    /// The release keys this computer had seen retired when the check
    /// started (the key floor, as recorded). Decisions use
    /// [`Self::retired_now`], which adds a key retired during the check.
    retired: Vec<KeyId>,
    /// Now, unix seconds, by this computer's clock.
    now: u64,
    /// The record was damaged and was set aside when it was read
    /// ([`Notice::RecordDamaged`], #856).
    damaged: bool,
    /// When this build was made, unix seconds ([`BUILT_AT`]): the floor for
    /// [`Notice::NeverVerified`] when the record holds no release seen.
    built_at: u64,
    /// Set when a signature by the standby key verified (the comment's
    /// global signature, [`comment_signed_by`]) while the current key
    /// wasn't retired yet: that proves the rotation whatever else the
    /// update says, so it is recorded even if the update is refused for
    /// its channel, version or time (the command line's rule, #263 review
    /// F1).
    proven: std::sync::Mutex<Option<KeyChange>>,
}

/// When this build was made, unix seconds (`build.rs`: `SOURCE_DATE_EPOCH`
/// or the time of the build).
const BUILT_AT: u64 = match u64::from_str_radix(env!("BATONLY_BUILT_AT"), 10) {
    Ok(at) => at,
    Err(_) => 0,
};

impl<'a> Trust<'a> {
    /// `keys`, with nothing seen yet.
    #[cfg(test)]
    fn fresh(keys: &'a ReleaseKeys, now: u64) -> Self {
        Self {
            keys,
            newest_seen: None,
            retired: Vec::new(),
            now,
            damaged: false,
            built_at: BUILT_AT,
            proven: std::sync::Mutex::new(None),
        }
    }

    /// `keys`, with what `dir`'s `update-seen.json` says was seen on
    /// `build`'s channel, read under the record's lock, at `now`.
    ///
    /// The rules are the command line's (`DataDir::load_update_record`):
    /// no file (or no data directory) records nothing. A damaged file (not
    /// the record's JSON, too large, a malformed time or key list) is set
    /// aside next to it as `update-seen.json.corrupt-<ms>` and the record
    /// starts again from this check, with a warning: the signing time and
    /// the key floor are lost with it, as when the file is deleted. A time
    /// more than a day past the clock is an error, never lowered: the check
    /// fails closed until the clock is right (or, with a right clock, the
    /// file is deleted). So is a file or directory another user owns or
    /// that can't be read.
    ///
    /// # Errors
    ///
    /// As above: the check is refused.
    fn load(
        keys: &'a ReleaseKeys,
        dir: &DataDir,
        build: Channel,
        now: u64,
    ) -> Result<Self, UpdateError> {
        let (seen, damaged) = dir
            .load_update_record_locked(timestamp(now))
            .map_err(|e| UpdateError::Other(format!("the update record can't be used: {e}")))?;
        if damaged {
            batonly_core::elog!(
                "batonly: update-seen.json was damaged and was set aside; the newest update signing time seen and the release keys seen retired start again from this check"
            );
        }
        Ok(Self {
            keys,
            newest_seen: seen.times.get(build.as_str()).copied(),
            retired: seen
                .retired_keys
                .iter()
                .filter_map(|k| KeyId::parse(k))
                .collect(),
            now,
            damaged,
            built_at: BUILT_AT,
            proven: std::sync::Mutex::new(None),
        })
    }

    /// The key change a check proved, if any.
    fn proven(&self) -> Option<KeyChange> {
        *self
            .proven
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The keys retired now: those recorded when the check started, and the
    /// key a verified standby signature retired during it ([`Self::proven`]).
    /// Every decision after that proof uses this list, so the rest of the
    /// same check or install (another endpoint, the install's retry on the
    /// releases repository, the package's own verification) refuses the
    /// retired key as a later check would (#854 review F1).
    fn retired_now(&self) -> Vec<KeyId> {
        let mut retired = self.retired.clone();
        if let Some(change) = self.proven()
            && !retired.contains(&change.retired)
        {
            retired.push(change.retired);
        }
        retired
    }
}

/// Unix seconds as a [`Timestamp`] (saturating; a time past `i64` is no
/// real clock).
fn timestamp(unix: u64) -> Timestamp {
    Timestamp::from_unix_seconds(i64::try_from(unix).unwrap_or(i64::MAX))
}

/// The data directory whose `update-seen.json` the app keeps: the one
/// `batonly update` keeps it in by default (`$BATONLY_DATA_DIR`, else
/// `~/.config/batonly`), so both agree on what was seen.
fn record_dir() -> DataDir {
    DataDir::new(record_dir_path())
}

/// Record what a check proved in `dir`'s `update-seen.json`, as
/// `batonly update` does: first a key change ([`Trust::proven`]: the
/// current key retired), then, for an update that passed every check,
/// its signing time as the newest seen: a beta-signed time in `beta`; a
/// stable one in `stable`, and on a beta build (graduation) in `beta` as
/// well. The record only moves forward. A write that fails is a warning,
/// not a failure: the check's answer stands, and the record is written by
/// the next check that can.
///
/// Returns the notice for a key change that was recorded ([`Notice::KeyChanged`],
/// #856): shown in the app, as well as written to standard error.
fn remember(
    dir: &DataDir,
    trust: &Trust<'_>,
    build: Channel,
    signed: Option<Signed>,
) -> Option<Notice> {
    let now = timestamp(trust.now);
    let mut notice = None;
    if let Some(change) = trust.proven() {
        match dir.record_retired_key(&change.retired.to_string(), now) {
            Ok(()) => {
                batonly_core::elog!(
                    "batonly: the release key changed: key {} signs Batonly releases now, and key {} is retired on this computer",
                    change.trusted,
                    change.retired
                );
                notice = Some(Notice::KeyChanged {
                    retired: change.retired.to_string(),
                    trusted: change.trusted.to_string(),
                });
            }
            Err(e) => batonly_core::elog!(
                "batonly: warning: could not record that release key {} is retired: {e}",
                change.retired
            ),
        }
    }
    let Some(signed) = signed else {
        return notice;
    };
    let channels: &[Channel] = match (signed.beta, build) {
        (true, _) => &[Channel::Beta],
        (false, Channel::Stable) => &[Channel::Stable],
        (false, Channel::Beta) => &[Channel::Beta, Channel::Stable],
    };
    for channel in channels {
        if let Err(e) = dir.record_update_seen(channel.as_str(), signed.time, now) {
            batonly_core::elog!(
                "batonly: warning: could not record the update's signing time: {e}"
            );
        }
    }
    notice
}

/// Something the user should know about the update record or the release
/// keys, shown in the update dialog and Settings (#856). The app has no
/// log file, and a Windows release build has no standard error to read, so
/// these were invisible. Key IDs only, never key material. Codes in
/// docs/dev/ui-contract.md § 0.3 (`update_key_changed`,
/// `update_record_damaged`); the evidence stays on disk
/// (`update-seen.json.corrupt-<ms>`, `retired_keys`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// A release signed by the standby key was seen: it signs Batonly
    /// releases now and the current key is retired on this computer.
    KeyChanged {
        /// The key ID retired (16 hex digits).
        retired: String,
        /// The key ID that signs releases now.
        trusted: String,
    },
    /// `update-seen.json` was damaged and was set aside; the newest signing
    /// time seen and the retired keys start again from this check.
    RecordDamaged,
    /// The newest release this computer has seen was signed more than 90
    /// days ago ([`batonly_update::STALE_AFTER`], the command line's
    /// `stale`), and the last check found nothing newer: releases come more
    /// often than that, so updates may be being held back (a mirror
    /// replaying an old manifest passes every check but this one, #878).
    /// Raised by a check that found nothing newer and removed by the next
    /// check that doesn't.
    Stale {
        /// That release's signing time, unix seconds.
        signed_at: u64,
    },
    /// No release has been seen on this channel (a fresh install, a deleted
    /// or damaged record), and this build is more than 90 days old (the
    /// same limit as [`Self::Stale`], counted from the build's own date,
    /// [`BUILT_AT`]): updates may never have been verified here. Without
    /// this floor a missing record would never warn under any answer
    /// (#878).
    NeverVerified {
        /// When this build was made, unix seconds.
        built_at: u64,
    },
    /// An update was started on Windows and this start is still the old
    /// version: the installer ended without installing (no administrator's
    /// approval, error 1602). Nothing was changed. Raised once, at start,
    /// from the note [`unfinished`] leaves (shown with the next offer).
    NotInstalled,
}

impl Notice {
    /// The notice's code in the app contract.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::KeyChanged { .. } => "update_key_changed",
            Self::RecordDamaged => "update_record_damaged",
            Self::Stale { .. } => "update_stale",
            Self::NeverVerified { .. } => "update_never_verified",
            Self::NotInstalled => "update_not_installed",
        }
    }
}

/// What the app knows about updates, for Settings and the update dialog
/// (`update_status`): kept for this run of the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The last check finished and offered nothing newer (its manifest was
    /// checked: key, channel, signing time, #855).
    pub up_to_date: bool,
    /// The signing time of the newest release this computer has seen on
    /// the build's channel, unix seconds: "no newer version seen since".
    pub newest_signed_at: Option<u64>,
    /// Notices raised this run, at most one of each kind (the later one).
    pub notices: Vec<Notice>,
    /// The last check was refused (a replayed older manifest, a retired or
    /// unknown key, a signing time in the future): why. `None` after a check
    /// that was not.
    pub refused: Option<UpdateError>,
    /// When `refused` was found (the clock of the check that found it,
    /// unix seconds): it stays until a verified check clears it, so it may
    /// be older than the last check.
    pub refused_at: Option<u64>,
}

impl Status {
    /// Add `notice`, replacing the one of its kind.
    fn note(&mut self, notice: Notice) {
        self.notices.retain(|n| n.code() != notice.code());
        self.notices.push(notice);
    }

    /// Notices a check or an install raised: a damaged record, a recorded
    /// key change.
    fn noted(&mut self, trust: &Trust<'_>, key_changed: Option<Notice>) {
        if trust.damaged {
            self.note(Notice::RecordDamaged);
        }
        if let Some(notice) = key_changed {
            self.note(notice);
        }
    }

    /// What a check that has run ([`Self::noted`] applied) leaves, by how it
    /// ended. The newest signing time is the larger of what the record held
    /// and the checked manifest's.
    ///
    /// Rules (#878):
    /// - "Up to date" needs a manifest whose signature was verified
    ///   ([`Checked::Current`]). A bare `204` from the releases repository
    ///   ([`Checked::Nothing`]) carries no signature, so it is not "up to
    ///   date" (that is what a hostile mirror at the last endpoint would
    ///   answer); it changes nothing the user is told, except the stale
    ///   warning below, which needs only the record.
    /// - A refusal with a code replaces the one shown; a check that fails
    ///   without one (no network, a `204`) leaves it, so an earlier finding
    ///   isn't hidden by the next quiet failure. Only a check whose
    ///   manifest verified clears it.
    /// - The warnings follow the record, after EVERY check that loaded it,
    ///   failed ones included, since a mirror that keeps a check failing
    ///   (a 404, a 5xx, garbage, a timeout) must not be able to hide them:
    ///   [`Notice::Stale`] when the newest release seen (the record's, or
    ///   this check's verified manifest) was signed more than 90 days ago;
    ///   [`Notice::NeverVerified`] when none was seen at all and this
    ///   build is more than 90 days old. Neither is shown with a newer
    ///   update on offer.
    /// - A refusal is kept with the time it was found ([`Self::refused_at`]),
    ///   since it outlives the checks after it.
    fn after_check(&mut self, trust: &Trust<'_>, result: &Result<Checked, UpdateError>) {
        let mut offers_newer = false;
        match result {
            Ok(checked) => {
                let (up_to_date, signed) = match checked {
                    Checked::Nothing => (false, None),
                    Checked::Current(signed) => (true, Some(signed.time)),
                    Checked::Newer(found) => {
                        offers_newer = true;
                        (false, Some(found.signed.time))
                    }
                };
                self.up_to_date = up_to_date;
                if !matches!(checked, Checked::Nothing) {
                    self.refused = None;
                    self.refused_at = None;
                }
                self.newest_signed_at = signed.into_iter().chain(trust.newest_seen).max();
            }
            Err(e) => {
                self.up_to_date = false;
                if e.code().is_some() {
                    self.refused = Some(e.clone());
                    self.refused_at = Some(trust.now);
                }
                self.newest_signed_at = self
                    .newest_signed_at
                    .into_iter()
                    .chain(trust.newest_seen)
                    .max();
            }
        }
        self.notices
            .retain(|n| !matches!(n, Notice::Stale { .. } | Notice::NeverVerified { .. }));
        if offers_newer {
            return;
        }
        match self.newest_signed_at {
            Some(signed_at) if batonly_update::signed_long_ago(signed_at, trust.now) => {
                self.notices.push(Notice::Stale { signed_at });
            }
            None if batonly_update::signed_long_ago(trust.built_at, trust.now) => {
                self.notices.push(Notice::NeverVerified {
                    built_at: trust.built_at,
                });
            }
            _ => {}
        }
    }
}

/// The app's [`Status`].
static STATUS: std::sync::Mutex<Status> = std::sync::Mutex::new(Status {
    up_to_date: false,
    newest_signed_at: None,
    notices: Vec::new(),
    refused: None,
    refused_at: None,
});

/// Run `f` on the app's status.
fn with_status<T>(f: impl FnOnce(&mut Status) -> T) -> T {
    f(&mut STATUS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// The app's [`Status`] now. A change fires `status-updated`
/// (`crate::STATUS_EVENT`): the window asks `update_status` again.
#[must_use]
pub fn status() -> Status {
    with_status(|s| s.clone())
}

/// Where a check looks and what it accepts.
#[derive(Clone, Copy)]
struct Lookup<'a> {
    /// The plugin's updaters, one per embedded key.
    updaters: &'a Updaters,
    /// The manifest client ([`manifest_client`]).
    client: &'a reqwest::Client,
    /// The endpoints, in order ([`check_endpoints`]).
    endpoints: &'a [Endpoint],
    /// This build's channel.
    build: Channel,
    /// Where packages may come from: [`PACKAGE_PREFIX`] in the app.
    packages: &'a str,
    /// The release keys and what this computer has seen.
    trust: &'a Trust<'a>,
}

/// An update the check found.
struct Offered {
    /// The update; for a manifest that offers nothing newer (`newer`
    /// false) the entry the probe read, only to be checked ([`installable`]).
    update: tauri_plugin_updater::Update,
    /// Whether it is newer than this app. If not, nothing is offered, but
    /// its signing time and key are still checked and recorded (#855).
    newer: bool,
    /// Whether the project's host decided the check ([`Endpoint::feed_host`]):
    /// [`fetch_verified`] then asks the releases repository once more if
    /// the package can't be fetched or doesn't verify.
    from_feed_host: bool,
}

/// An update [`installable`] took: who signed it and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Signed {
    /// The embedded key that signed it.
    signer: KeyId,
    /// Its signing time, unix seconds (SC-07).
    time: u64,
    /// Signed for the beta channel (`channel:beta`).
    beta: bool,
}

/// An update that may be installed, read by its signer's updater.
struct Found {
    /// The update, bound to the key that signed it ([`rebind`]).
    update: tauri_plugin_updater::Update,
    /// As [`Offered::from_feed_host`].
    from_feed_host: bool,
    /// Who signed it and when.
    signed: Signed,
}

/// The update the first usable endpoint offers, if it is newer: fetched
/// with the manifest's size limit, then read by the plugin, which takes
/// this platform's entry and compares versions as its own check does.
///
/// The endpoints are asked in order, as the plugin's check asks them.
///
/// The project's host ([`Endpoint::feed_host`]) is given its own time limit.
/// While a later endpoint remains, it decides only with an update a
/// `build` app may install ([`installable`]) that is newer than this one.
/// Anything else from it (nothing to offer, an older or the same version,
/// a manifest that can't be read or whose update may not be installed, an
/// error, no answer in time) is passed over for the next endpoint and
/// leaves no failure behind: the check then ends as the releases
/// repository's answer says. As the last endpoint (once the releases
/// repository's is dropped), its answer is taken as the releases
/// repository's is.
///
/// From the releases repository: an answer of `204 No Content` has nothing
/// to offer, and that ends the check. One that fails, is too large or
/// isn't a manifest for this platform is passed over for the next, and the
/// last such failure is the error when none is usable. One that answers
/// another status (a `404` before the first release is published) is
/// passed over too, and when that is all that happened the error is
/// [`NO_MANIFEST`], the plugin's own words for it. The update it offers
/// is returned as it is; [`look_for`] decides whether it may be installed.
///
/// A manifest from the last endpoint that offers nothing newer is returned
/// too, with `newer` false and the signature the probe read
/// ([`Updaters`]): the caller checks it as it checks an update (#855).
async fn offered(look: &Lookup<'_>) -> Result<Option<Offered>, UpdateError> {
    let reader = look.updaters.reader()?;
    let mut failure = UpdateError::Other(NO_MANIFEST.into());
    for (i, endpoint) in look.endpoints.iter().enumerate() {
        let fetched = fetch::get_bounded_within(
            look.client,
            endpoint.url.as_str(),
            "application/json",
            What::Manifest,
            fetch::MANIFEST_MAX,
            endpoint.feed_host,
        )
        .await;
        let from_feed_host = endpoint.feed_host.is_some();
        if from_feed_host && i + 1 < look.endpoints.len() {
            if let Some(update) = from_feed_host_first(look, fetched) {
                return Ok(Some(Offered {
                    update,
                    newer: true,
                    from_feed_host,
                }));
            }
            continue;
        }
        let bytes = match fetched {
            Ok(bytes) => bytes,
            Err(FetchError::NoContent(_)) => return Ok(None),
            Err(FetchError::Status { .. }) => continue,
            Err(e) => {
                failure = e.into();
                continue;
            }
        };
        let unreadable =
            |e: String| UpdateError::Other(format!("the update manifest can't be read: {e}"));
        // The plugin says "no entry for this platform" as an error, not as
        // `None`: it is the one reading failure with a code (#878).
        let plugin = |e: tauri_plugin_updater::Error| match e {
            tauri_plugin_updater::Error::TargetNotFound(_)
            | tauri_plugin_updater::Error::TargetsNotFound(_) => UpdateError::refused(
                REFUSED_NO_PLATFORM,
                format!("the update manifest can't be read: {e}"),
            ),
            e => unreadable(e.to_string()),
        };
        let read = serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|e| unreadable(e.to_string()))
            .and_then(|manifest| {
                // A manifest that offers nothing newer gives the plugin's
                // reader no update and no signature: the probe reads the
                // platform's entry whatever its version, to be checked as
                // a newer one is (#855).
                match reader
                    .restore_update(manifest.clone())
                    .map_err(plugin)?
                {
                    Some(update) => Ok((update, true)),
                    None => look
                        .updaters
                        .probe
                        .restore_update(manifest)
                        .map_err(plugin)?
                        .map(|update| (update, false))
                        .ok_or_else(|| {
                            UpdateError::refused(
                                REFUSED_NO_PLATFORM,
                                "the update manifest can't be read: it has no entry for this platform",
                            )
                        }),
                }
            });
        match read {
            Ok((update, newer)) => {
                return Ok(Some(Offered {
                    update,
                    newer,
                    from_feed_host,
                }));
            }
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

/// What the project's host offers, asked before another endpoint, if it is
/// an update a `build` app may install that is newer than this one;
/// otherwise `None`, whatever the reason.
fn from_feed_host_first(
    look: &Lookup<'_>,
    fetched: Result<Vec<u8>, FetchError>,
) -> Option<tauri_plugin_updater::Update> {
    let manifest = serde_json::from_slice::<serde_json::Value>(&fetched.ok()?).ok()?;
    let update = look
        .updaters
        .reader()
        .ok()?
        .restore_update(manifest)
        .ok()??;
    installable(look.build, &update, look.packages, look.trust).ok()?;
    Some(update)
}

/// The update's package, fetched with the package's size limit. Not yet
/// verified: [`tauri_plugin_updater::Update::install`] does that.
async fn package(
    client: &reqwest::Client,
    update: &tauri_plugin_updater::Update,
) -> Result<Vec<u8>, FetchError> {
    fetch::get_bounded(
        client,
        update.download_url.as_str(),
        "application/octet-stream",
        What::Package,
        fetch::PACKAGE_MAX,
    )
    .await
}

/// Whether a `build`-channel app may install the package `signature` was
/// made for. `signature` is the manifest's: base64 of a minisign signature
/// file, exactly what the updater plugin verifies the download against.
///
/// `scripts/release/updater.py` signs a beta package with a `channel:beta`
/// field in the trusted comment
/// (`timestamp:…\tfile:…\tversion:…\tchannel:beta`) and a stable package
/// with no `channel:` field; `verify-release.py` requires exactly that
/// before a release is published. A stable build installs only packages
/// with no channel field. A beta build also takes `channel:beta`, and still
/// takes stable packages: that is graduation, the beta feed naming a stable
/// release. Any other channel, or a signature that can't be read, is
/// refused on both.
///
/// # Why reading the comment here, before the download, is sound
///
/// The package isn't downloaded yet, but [`installable`] has checked the
/// comment's global signature against the release key first
/// ([`comment_signed_by`]). And [`install`] has the plugin verify the package against this same
/// signature string (`Update::install` → `Update::verify` →
/// `verify_signature` with `self.signature`), with the same parser as here
/// (`minisign_verify::Signature::decode`), and minisign's global signature
/// covers the trusted comment (`PublicKey::verify` checks it over the
/// signature and the comment's bytes). So the comment read here is the one
/// verified there. Whoever strips or edits `channel:beta` to get a beta
/// past this check has changed the comment, and the release key's global
/// signature no longer matches: the check refuses it, and so would the
/// install. Left intact, the
/// field is refused here. Either way no stable build installs a beta.
///
/// # Errors
///
/// The package isn't for this build's channel, or its signature can't be
/// read.
fn signed_channel_ok(build: Channel, signature: &str) -> Result<(), String> {
    let comment = trusted_comment(signature)?;
    let channels: Vec<&str> = comment
        .split('\t')
        .filter_map(|field| field.strip_prefix("channel:"))
        .collect();
    match (build, channels.as_slice()) {
        (_, []) | (Channel::Beta, ["beta"]) => Ok(()),
        (Channel::Stable, ["beta"]) => Err(
            "the update is signed for the beta channel and this is a stable build; ignored".into(),
        ),
        _ => Err("the update is signed for a channel this build doesn't know; ignored".into()),
    }
}

/// The trusted comment of `signature` (the manifest's: base64 of a
/// minisign signature file), as the plugin reads it. Read alone, nothing
/// vouches for it; [`installable`] has [`comment_signed_by`] check it
/// against the release key first.
///
/// # Errors
///
/// The signature can't be read.
fn trusted_comment(signature: &str) -> Result<String, String> {
    use base64::Engine as _;
    let unreadable = || "the update's signature can't be read; ignored".to_string();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|_| unreadable())?;
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable())?;
    let signature = minisign_verify::Signature::decode(text).map_err(|_| unreadable())?;
    Ok(signature.trusted_comment().to_owned())
}

/// Whether `update`'s signature names the version its manifest announces.
/// The plugin requires that after the download (`requireSignedVersion`,
/// which `restore_update` forces on): the first `version:` field of the
/// trusted comment, less any leading `v`, must be the announced version
/// (`verify_signed_version`). The rule here is that one, or stricter: the
/// announced version is the plugin's own spelling of it
/// (`Update::version`), so a field equal to it is one the plugin takes.
/// Read before the download, as the channel is ([`signed_channel_ok`]):
/// an update that names one version and is signed for another is passed
/// over, not fetched only to fail.
///
/// # Errors
///
/// The signature names another version or none, or can't be read.
fn signed_version_ok(update: &tauri_plugin_updater::Update) -> Result<(), String> {
    let comment = trusted_comment(&update.signature)?;
    match comment
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"))
    {
        Some(signed) if signed.trim_start_matches('v') == update.version => Ok(()),
        Some(signed) => Err(format!(
            "the update is announced as {} and signed as {}; ignored",
            shown(&update.version),
            shown(signed)
        )),
        None => Err("the update's signature names no version; ignored".into()),
    }
}

/// At most [`SHOWN`] characters of `text`, escaped, for an error message:
/// a manifest's text is the server's to choose, and can be long.
fn shown(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(SHOWN).collect();
    let more = if chars.next().is_some() { "…" } else { "" };
    format!("\"{}\"{more}", head.escape_debug())
}

/// How many characters of a manifest's text an error message shows.
const SHOWN: usize = 40;

/// The release key in `file` (a `minisign.pub` file, as
/// [`ReleaseKeys::public_key_file`] gives it): its key id and its Ed25519
/// public key. Read as `minisign_verify::PublicKey::decode` reads it: the
/// second line, base64 of the algorithm (`Ed` or `ED`), the 8-byte key id
/// and the 32-byte key.
fn release_key(file: &str) -> Option<([u8; 8], ed25519_dalek::VerifyingKey)> {
    use base64::Engine as _;
    let base64 = &base64::engine::general_purpose::STANDARD;
    let bin = base64.decode(file.lines().nth(1)?).ok()?;
    let (alg, rest) = bin.split_first_chunk::<2>()?;
    let (id, public) = rest.split_first_chunk::<8>()?;
    if !matches!(alg, b"Ed" | b"ED") {
        return None;
    }
    let public: &[u8; 32] = public.try_into().ok()?;
    Some((*id, ed25519_dalek::VerifyingKey::from_bytes(public).ok()?))
}

/// Which embedded key signed the trusted comment of `signature` (the
/// manifest's: base64 of a minisign signature file), checked without the
/// package, under the command line's trust rules
/// ([`ReleaseKeys::trusted_signer`]): a key in `retired` is refused
/// ([`UpdateError::KeyRetired`]) and so is one `keys` doesn't hold
/// ([`UpdateError::KeyUnknown`]), both before any verification. For an
/// embedded key, minisign's global signature (Ed25519 over the 64 bytes of
/// the package's signature followed by the trusted comment) must verify
/// under it. That is the message and key the plugin's verification checks
/// after the download (`minisign_verify::PublicKey::verify`, given this
/// key, [`rebind`]), so a genuine release signature passes, and a comment
/// edited without the key does not. Whether the package matches is still
/// only known after the download ([`verified_package`]).
///
/// Returns the signer and, for the standby key while the current one
/// isn't retired, the key change the verified signature proves.
///
/// # Errors
///
/// The signature can't be read, names a retired or unknown key, or isn't
/// that key's.
fn comment_signed_by(
    keys: &ReleaseKeys,
    retired: &[KeyId],
    signature: &str,
) -> Result<(KeyId, Option<KeyChange>), UpdateError> {
    use base64::Engine as _;
    let unreadable = || UpdateError::Other("the update's signature can't be read; ignored".into());
    let not_ours = || {
        UpdateError::refused(
            REFUSED_SIGNATURE,
            "the update's signature isn't the release key's; ignored",
        )
    };
    let base64 = &base64::engine::general_purpose::STANDARD;
    let text = String::from_utf8(base64.decode(signature).map_err(|_| unreadable())?)
        .map_err(|_| unreadable())?;
    // The plugin's parser first: what it refuses is refused here too.
    let parsed = minisign_verify::Signature::decode(&text).map_err(|_| unreadable())?;
    // Its lines again, for the bytes it keeps to itself: line 2 is the
    // algorithm, the key id and the package's signature; line 4 the
    // global signature.
    let mut lines = text.lines();
    let mut line = |skip: usize| {
        lines
            .nth(skip)
            .and_then(|line| base64.decode(line).ok())
            .ok_or_else(unreadable)
    };
    let (first, global) = (line(1)?, line(1)?);
    let (alg, rest) = first.split_first_chunk::<2>().ok_or_else(unreadable)?;
    let (id, sig) = rest.split_first_chunk::<8>().ok_or_else(unreadable)?;
    let global = <[u8; 64]>::try_from(global.as_slice()).map_err(|_| unreadable())?;
    // Release packages are signed prehashed (`ED`). The global signature
    // doesn't cover these two bytes, so a legacy `Ed` here is refused
    // rather than left for the package's verification to fail.
    if alg != b"ED" || sig.len() != 64 {
        return Err(unreadable());
    }
    let signer = KeyId::of_line(&base64.encode(&first)).ok_or_else(unreadable)?;
    let change = keys.trusted_signer(signer, retired)?;
    let file = keys.public_key_file(signer).ok_or_else(not_ours)?;
    let (release_id, release) = release_key(file).ok_or_else(not_ours)?;
    if *id != release_id {
        return Err(not_ours());
    }
    let mut message = sig.to_vec();
    message.extend_from_slice(parsed.trusted_comment().as_bytes());
    release
        .verify_strict(&message, &ed25519_dalek::Signature::from_bytes(&global))
        .map_err(|_| not_ours())?;
    Ok((signer, change))
}

/// The signing time in `signature`'s trusted comment (SC-07): its one
/// `timestamp:` field, as `scripts/release/updater.py` writes it
/// (`timestamp:<unix seconds>\tfile:…\tversion:…`), parsed by the command
/// line's rule ([`batonly_update::keys::parse_signing_time`]: decimal, no
/// sign or leading zero, not before 2026-01-01). Read unverified, like the
/// channel and the version; [`installable`] has [`comment_signed_by`]
/// verify the comment first.
///
/// # Errors
///
/// No such field, more than one, or a malformed time.
fn signed_time(signature: &str) -> Result<u64, UpdateError> {
    let comment = trusted_comment(signature)?;
    let label = batonly_update::keys::SIGNED_AT_LABEL;
    let times: Vec<&str> = comment
        .split('\t')
        .filter_map(|field| field.strip_prefix(label))
        .collect();
    match times.as_slice() {
        [time] => batonly_update::keys::parse_signing_time(time).ok_or_else(|| {
            UpdateError::Other(format!(
                "the update's signing time {} isn't one; ignored",
                shown(time)
            ))
        }),
        [] => Err(UpdateError::Other(
            "the update's signature names no signing time; ignored".into(),
        )),
        _ => Err(UpdateError::Other(
            "the update's signature names more than one signing time; ignored".into(),
        )),
    }
}

/// Whether `signature`'s trusted comment is a beta package's
/// (`channel:beta`; [`signed_channel_ok`] has refused any other channel).
fn beta_signed(signature: &str) -> Result<bool, UpdateError> {
    Ok(trusted_comment(signature)?
        .split('\t')
        .any(|field| field == "channel:beta"))
}

/// Whether a `build`-channel app may install `update`, wherever its
/// manifest was read: its package must come from under `packages` (the
/// releases repository, [`PACKAGE_PREFIX`], in the app), and its
/// signature's trusted comment must be signed by an embedded key that
/// isn't retired ([`comment_signed_by`]), name the build's channel
/// ([`signed_channel_ok`]) and the version the manifest announces
/// ([`signed_version_ok`]), and carry a signing time not before the newest
/// seen on the build's channel nor more than a day past the clock
/// ([`signed_time`], [`batonly_update::check_signing_time`]). All of it is
/// checked before the download; the package itself is verified after it.
///
/// A key change the verified comment proves is noted in `trust` (also when
/// a later check here refuses the update).
fn installable(
    build: Channel,
    update: &tauri_plugin_updater::Update,
    packages: &str,
    trust: &Trust<'_>,
) -> Result<Signed, UpdateError> {
    if !update.download_url.as_str().starts_with(packages) {
        return Err(UpdateError::refused(
            REFUSED_OUTSIDE,
            format!("the update manifest points outside {packages}; ignored"),
        ));
    }
    let (signer, change) = comment_signed_by(trust.keys, &trust.retired_now(), &update.signature)?;
    if let Some(change) = change {
        *trust
            .proven
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(change);
    }
    signed_channel_ok(build, &update.signature)
        .map_err(|text| UpdateError::refused(REFUSED_CHANNEL, text))?;
    signed_version_ok(update).map_err(|text| UpdateError::refused(REFUSED_VERSION, text))?;
    let signed_at = signed_time(&update.signature)?;
    batonly_update::check_signing_time(signed_at, trust.newest_seen, trust.now)?;
    Ok(Signed {
        signer,
        time: signed_at,
        beta: beta_signed(&update.signature)?,
    })
}

/// `update` read again by its signer's updater, so the plugin verifies its
/// package against that key ([`Updaters`]). The manifest is the same
/// (`raw_json`, what the first updater read), and so must be what it says.
///
/// # Errors
///
/// No updater for that key, or the manifest reads differently.
fn rebind(
    updaters: &Updaters,
    update: &tauri_plugin_updater::Update,
    signer: KeyId,
) -> Result<tauri_plugin_updater::Update, UpdateError> {
    let changed = || UpdateError::Other("the update manifest can't be read again; ignored".into());
    let updater = updaters.of(signer).ok_or_else(changed)?;
    let again = updater
        .restore_update(update.raw_json.clone())
        .map_err(|_| changed())?
        .ok_or_else(changed)?;
    let same = again.signature == update.signature
        && again.download_url == update.download_url
        && again.version == update.version
        && again.target == update.target;
    if !same {
        return Err(changed());
    }
    Ok(again)
}

/// What a check found.
enum Checked {
    /// The releases repository has no manifest yet (`204`).
    Nothing,
    /// A manifest that offers nothing newer than this app, and passed the
    /// checks an update does (key, channel, version, signing time): the
    /// signing time is the newest seen, as the command line records it for
    /// "up to date" (#855).
    Current(Signed),
    /// A newer update that may be installed.
    Newer(Box<Found>),
}

/// What `look` finds. A manifest is checked ([`installable`]) whether or
/// not it offers something newer: one that fails (a replayed older
/// manifest from a hostile mirror, a retired or unknown key, a time in the
/// future) is refused as the command line refuses it, not taken as "up to
/// date" (#855). A newer update is bound to the key that signed it.
async fn look_for(look: &Lookup<'_>) -> Result<Checked, UpdateError> {
    let Some(found) = offered(look).await? else {
        return Ok(Checked::Nothing);
    };
    let signed = installable(look.build, &found.update, look.packages, look.trust)?;
    if !found.newer {
        return Ok(Checked::Current(signed));
    }
    Ok(Checked::Newer(Box::new(Found {
        update: rebind(look.updaters, &found.update, signed.signer)?,
        from_feed_host: found.from_feed_host,
        signed,
    })))
}

/// The update `look` finds, if it's newer and [`installable`], bound to
/// the key that signed it.
async fn newer_from(look: &Lookup<'_>) -> Result<Option<Found>, UpdateError> {
    Ok(match look_for(look).await? {
        Checked::Newer(found) => Some(*found),
        Checked::Current(_) | Checked::Nothing => None,
    })
}

/// The update, if it's newer, its package comes from the releases repo and
/// it is signed for this build's channel, as the version it announces and
/// no earlier than the newest seen, by a trusted key.
async fn newer<R: Runtime>(
    app: &AppHandle<R>,
    keys: &ReleaseKeys,
    trust: &Trust<'_>,
) -> Result<Checked, UpdateError> {
    let (updaters, client, endpoints) =
        (updaters(app, keys)?, manifest_client()?, check_endpoints()?);
    let look = Lookup {
        updaters: &updaters,
        client: &client,
        endpoints: &endpoints,
        build: Channel::BUILT,
        packages: PACKAGE_PREFIX,
        trust,
    };
    look_for(&look).await
}

/// Event: an update is available; the payload is an [`Available`].
pub const UPDATE_EVENT: &str = "update-available";

/// A newer version the user can install.
#[derive(Debug, Clone, Serialize)]
pub struct Available {
    /// The new version.
    pub version: String,
    /// The version running now.
    pub current: String,
}

/// Look for a newer version. `Ok(None)` when there is none or this build
/// has no updater. What the check proved (a key change, the update's
/// signing time) is recorded in `update-seen.json` ([`remember`]).
///
/// # Errors
///
/// The check failed (network, a manifest that is too large or doesn't
/// parse, a record that can't be used), or the update offered isn't one
/// this build may install (a package outside the releases repository, one
/// signed by a retired or unknown key, for another channel, as another
/// version, or before the newest update seen).
pub async fn check<R: Runtime>(app: &AppHandle<R>) -> Result<Option<Available>, UpdateError> {
    let Some(keys) = release_keys() else {
        return Ok(None);
    };
    let dir = record_dir();
    let trust = Trust::load(keys, &dir, Channel::BUILT, batonly_update::unix_now())?;
    let checked = newer(app, keys, &trust).await;
    let signed = match &checked {
        Ok(Checked::Newer(found)) => Some(found.signed),
        Ok(Checked::Current(signed)) => Some(*signed),
        Ok(Checked::Nothing) | Err(_) => None,
    };
    let key_changed = remember(&dir, &trust, Channel::BUILT, signed);
    with_status(|status| {
        status.noted(&trust, key_changed);
        status.after_check(&trust, &checked);
    });
    let _ = app.emit_to(crate::windows::MAIN, crate::STATUS_EVENT, ());
    Ok(match checked? {
        Checked::Newer(f) => Some(Available {
            version: f.update.version.clone(),
            current: f.update.current_version.clone(),
        }),
        Checked::Current(_) | Checked::Nothing => None,
    })
}

/// Check once, and tell the window if there is something to install.
pub async fn check_and_announce<R: Runtime>(app: AppHandle<R>) {
    match check(&app).await {
        Ok(Some(a)) => {
            let _ = app.emit_to(crate::windows::MAIN, UPDATE_EVENT, &a);
        }
        Ok(None) => {}
        Err(e) => batonly_core::elog!("batonly: update check failed: {e}"),
    }
}

/// Whether an install is under way ([`install`] runs one at a time).
static INSTALLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Holds `flag` set while it lives: the one install allowed at a time.
#[derive(Debug)]
struct OneAtATime(&'static std::sync::atomic::AtomicBool);

impl OneAtATime {
    /// Set `flag`, or [`UpdateError::InstallRunning`] if it was set already.
    fn take(flag: &'static std::sync::atomic::AtomicBool) -> Result<Self, UpdateError> {
        use std::sync::atomic::Ordering;
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self(flag))
            .map_err(|_| UpdateError::InstallRunning)
    }
}

impl Drop for OneAtATime {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// An install's failure, in words.
fn install_failed(e: &dyn std::fmt::Display) -> UpdateError {
    UpdateError::Other(format!("Couldn't install the update: {e}"))
}

/// `bytes`, the package of `update`, verified by the app itself against
/// the embedded key set under the key floor
/// ([`ReleaseKeys::verify_release`], the command line's verification:
/// exactly four lines, no `\r`, prehashed), and then by the plugin
/// against its key, the signer's ([`rebind`]), with the version in its
/// signature. Both must pass.
///
/// # Errors
///
/// Either verification fails.
fn verify_package(
    update: &tauri_plugin_updater::Update,
    bytes: &[u8],
    trust: &Trust<'_>,
) -> Result<(), UpdateError> {
    use base64::Engine as _;
    let minisig = base64::engine::general_purpose::STANDARD
        .decode(&update.signature)
        .map_err(|_| install_failed(&"the update's signature can't be read"))?;
    trust
        .keys
        .verify_release(bytes, &minisig, &trust.retired_now())
        .map_err(|e| match UpdateError::from(e) {
            UpdateError::Other(text) => install_failed(&text),
            coded => coded,
        })?;
    update.verify(bytes).map_err(|e| install_failed(&e))
}

/// `update`'s package (at most [`fetch::PACKAGE_MAX`] bytes), verified
/// ([`verify_package`]).
async fn verified_package(
    client: &reqwest::Client,
    update: &tauri_plugin_updater::Update,
    trust: &Trust<'_>,
) -> Result<Vec<u8>, UpdateError> {
    let bytes = package(client, update).await.map_err(|e| match e {
        e @ FetchError::TooLarge { .. } => UpdateError::from(e),
        e => install_failed(&e),
    })?;
    verify_package(update, &bytes, trust)?;
    Ok(bytes)
}

/// The update `look` finds and its package, verified.
///
/// When the project's host decided the check and its update's package
/// can't be fetched or doesn't verify, the releases repository's endpoints
/// alone are asked once more, and their update, which must pass every
/// check again, is fetched and verified instead. That happens at most
/// once: an update from the releases repository that fails is the
/// failure. So a host that offers an update whose package fails holds no
/// install back while the releases repository has a good one.
async fn fetch_verified(
    look: &Lookup<'_>,
    packages: &reqwest::Client,
) -> Result<(Found, Vec<u8>), UpdateError> {
    let no_update = || UpdateError::Other("No update is available any more.".into());
    let found = newer_from(look).await?.ok_or_else(no_update)?;
    let failure = match verified_package(packages, &found.update, look.trust).await {
        Ok(bytes) => return Ok((found, bytes)),
        Err(e) if found.from_feed_host => e,
        Err(e) => return Err(e),
    };
    let repository: Vec<Endpoint> = look
        .endpoints
        .iter()
        .filter(|endpoint| endpoint.feed_host.is_none())
        .cloned()
        .collect();
    if repository.is_empty() {
        return Err(failure);
    }
    let again = Lookup {
        endpoints: &repository,
        ..*look
    };
    let Some(found) = newer_from(&again).await? else {
        return Err(failure);
    };
    let bytes = verified_package(packages, &found.update, look.trust).await?;
    Ok((found, bytes))
}

/// The connector around an install (G10): stopped before the files are
/// replaced and started after, so the running program is never swapped
/// underneath.
pub(crate) trait ConnectorAroundInstall {
    /// Stop it if it runs. `Err` (the window's words): a running one could
    /// not be stopped.
    fn stop(&self) -> impl std::future::Future<Output = Result<Before, StopFailed>> + Send;
    /// Start it after the install, written again for the new program. `Err`:
    /// it could not. `Before::Idle`: written again, not started.
    fn start(&self, before: Before)
    -> impl std::future::Future<Output = Result<(), String>> + Send;
    /// Bring it back after a stop that did not work or an install that did
    /// not: waits until a job that is still ending is gone, then loads it,
    /// only while the person's switch is on.
    fn resume(&self) -> impl std::future::Future<Output = Resume> + Send;
    /// Why a [`Resume::Refused`] could not be told in the window's words,
    /// when the cause is one the person can act on (a model key left in the
    /// service file). Asked only after a refusal. Nothing by default.
    fn why_not_back(&self) -> impl std::future::Future<Output = Option<&'static str>> + Send {
        async { None }
    }
}

/// A stop that did not work: the window's words, and whether it is known to
/// have been running or stopping (then it is brought back). When the state
/// could not even be read nothing is started: it may have been switched off,
/// and an update never switches sharing on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StopFailed {
    pub words: String,
    pub resume: bool,
}

/// What the window adds when the state of sharing is not known after a stop
/// that could not be read.
pub(crate) const STATE_UNKNOWN: &str = " Check in Batonly whether sharing is on.";

/// What the connector was doing before the update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Before {
    /// No service of this app's, or switched off: left alone.
    Nothing,
    /// Running: stopped for the install, started after.
    Running,
    /// Installed and enabled but not running (it had ended or was stopped):
    /// written again for the new program so it is not lost, not started.
    Idle,
}

/// What the window adds when sharing could not be brought back.
pub(crate) const NOT_BROUGHT_BACK: &str = " Sharing is off now: open Batonly and turn it on.";
/// What it adds when the service was refused and so not started again (no
/// "service" on screen, #1319: as `START_REFUSED_TEXT`).
pub(crate) const REFUSED_NOT_BROUGHT_BACK: &str = " Sharing is off: what starts it on this computer was set up another way, or changed. Open Batonly and turn sharing on to set it up again.";
/// What it adds when sharing could not be stopped and is still on (Windows:
/// never "off" while a connector runs).
pub(crate) const STILL_RUNNING: &str = " Sharing is still running: Batonly could not stop it. If you started the connector in a terminal, stop it there, then try the update again.";
/// What it adds when the person had switched sharing off meanwhile.
pub(crate) const LEFT_OFF: &str = " Sharing stays off, as you set it.";

pub(crate) use crate::connector_service::Resume;

/// What the window adds after a resume: nothing when it is back.
fn resume_note(r: Resume) -> &'static str {
    match r {
        Resume::Back => "",
        Resume::Off => LEFT_OFF,
        Resume::Refused => REFUSED_NOT_BROUGHT_BACK,
        Resume::Failed => NOT_BROUGHT_BACK,
        Resume::StillRunning => STILL_RUNNING,
    }
}

/// [`resume_note`], with the cause added when the refusal is for a model key
/// left in the service file (so the person is told what to do about it).
async fn note_after<C: ConnectorAroundInstall>(connector: &C, r: Resume) -> String {
    let note = resume_note(r);
    if r == Resume::Refused
        && let Some(why) = connector.why_not_back().await
    {
        return format!("{note} {why}");
    }
    note.to_owned()
}

/// Run `install` with the connector stopped around it: stop, install,
/// start. A stop that fails refuses the install (nothing is swapped under a
/// running connector) and brings sharing back, saying so only if it did; a
/// failed install leaves the old version, started as it was; an install that
/// works but cannot start sharing again is an error too, so it is never
/// silently off.
pub(crate) async fn around_install<C, T, E>(
    connector: &C,
    install: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    C: ConnectorAroundInstall,
    E: From<String> + std::fmt::Display,
{
    let before = match connector.stop().await {
        Ok(before) => before,
        // Nothing was touched: the words say so themselves.
        Err(failed) if failed.words == crate::connector_service::NOTE_NOT_SAVED_TEXT => {
            return Err(E::from(failed.words));
        }
        Err(failed) if !failed.resume => {
            return Err(E::from(format!("{}{STATE_UNKNOWN}", failed.words)));
        }
        Err(failed) => {
            let note = note_after(connector, connector.resume().await).await;
            return Err(E::from(format!("{}{note}", failed.words)));
        }
    };
    let result = install();
    if before != Before::Nothing {
        if result.is_ok() {
            if let Err(words) = connector.start(before).await {
                return Err(E::from(words));
            }
        } else if before == Before::Running {
            // The old version stays; the install's own error is the one
            // shown, with what became of sharing when that is not "back".
            let note = note_after(connector, connector.resume().await).await;
            if !note.is_empty() {
                return result.map_err(|e| E::from(format!("{e}{note}")));
            }
        }
    }
    result
}

/// At start: if the last start began an update that is not installed (the
/// installer ended, see [`unfinished`]), raise [`Notice::NotInstalled`] and
/// tell the window.
pub fn note_unfinished_install<R: Runtime>(app: &AppHandle<R>) {
    let running = app.package_info().version.to_string();
    let outcome = unfinished::after_start(&record_dir_path(), &running);
    if outcome == Some(unfinished::Outcome::NotInstalled) {
        batonly_core::elog!(
            "batonly: the last update may not have been installed (the same version is running as when it began)"
        );
        with_status(|status| status.note(Notice::NotInstalled));
        let _ = app.emit_to(crate::windows::MAIN, crate::STATUS_EVENT, ());
    }
}

/// The path of [`record_dir`].
fn record_dir_path() -> std::path::PathBuf {
    DataDir::default_root()
}

/// Restart after an install, leaving the note that tells the new start
/// its launch arguments are the old start's (`open_arg::restart`).
fn restart_app<R: Runtime>(app: &AppHandle<R>) -> ! {
    use tauri::Manager as _;
    match app.try_state::<crate::background::Background>() {
        Some(bg) => {
            let dir = bg.settings.dir().to_path_buf();
            crate::open_arg::restart(app, &dir)
        }
        None => app.restart(),
    }
}

/// Download the update (at most [`fetch::PACKAGE_MAX`] bytes), verify it
/// against the key that signed it (and the version in its signature),
/// record its signing time, install it and restart ([`fetch_verified`]).
///
/// One install runs at a time: a call while another is under way returns
/// [`UpdateError::InstallRunning`] at once, so two downloads (each up to
/// [`fetch::PACKAGE_MAX`] in memory) never overlap.
///
/// # Errors
///
/// Another install is running, no update, or downloading, verifying or
/// installing failed. Nothing is installed unless the signature verifies.
pub async fn install<R: Runtime>(app: &AppHandle<R>) -> Result<(), UpdateError> {
    let Some(keys) = release_keys() else {
        return Err("This build has no updater.".to_owned().into());
    };
    // Released when this call returns with an error; on success the app
    // restarts with it held.
    let _one = OneAtATime::take(&INSTALLING)?;
    let dir = record_dir();
    let trust = Trust::load(keys, &dir, Channel::BUILT, batonly_update::unix_now())?;
    let (updaters, client, endpoints) =
        (updaters(app, keys)?, manifest_client()?, check_endpoints()?);
    let packages = package_client().map_err(|e| install_failed(&e))?;
    let look = Lookup {
        updaters: &updaters,
        client: &client,
        endpoints: &endpoints,
        build: Channel::BUILT,
        packages: PACKAGE_PREFIX,
        trust: &trust,
    };
    let fetched = fetch_verified(&look, &packages).await;
    let signed = fetched.as_ref().ok().map(|(found, _)| found.signed);
    let key_changed = remember(&dir, &trust, Channel::BUILT, signed);
    with_status(|status| status.noted(&trust, key_changed));
    let _ = app.emit_to(crate::windows::MAIN, crate::STATUS_EVENT, ());
    let (found, bytes) = fetched?;
    // Verifies the bytes against the manifest's signature again first.
    // The service runs the program inside the app: stop it, replace the
    // files, start it again (the new program, at the same path).
    let pause = crate::connector_service::UpdatePause::system();
    let install = async {
        let installed = around_install(&pause, || {
            // Windows: the installer takes over and ends this process, so
            // the next start tells whether it installed ([`unfinished`]).
            let note_dir = record_dir_path();
            if cfg!(windows) {
                unfinished::note_started(&note_dir, &found.update.current_version);
            }
            found.update.install(bytes).map_err(|e| {
                // The installer did not start: no start follows.
                unfinished::forget(&note_dir);
                package_install::install_error(&e)
            })
        })
        .await;
        match installed {
            Ok(()) => {
                // Reported (if the person opted in) when the app is back.
                crate::vitals::note_for_next_start(app, &crate::vitals::Event::UpdateInstalled);
                // Restarted from inside, so an invitation that waited for the
                // update does not start as the app ends.
                restart_app(app)
            }
            Err(e) => Err::<(), UpdateError>(e),
        }
    };
    // An open sharing invitation is withdrawn first, on every platform (on
    // Windows the updater ends the process itself and no exit event comes),
    // and none can be opened until the install has returned.
    crate::sharer_pair::withdraw_before_update(app, install).await
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use base64::Engine as _;
    use batonly_relay_client::device_dir::DataDir;
    use tauri_plugin_updater::UpdaterExt;

    use super::fetch::testing::{Reply, Server, client, feed_client};
    use super::fetch::{MANIFEST_MAX, PACKAGE_MAX};

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/updater")
            .join(name)
    }

    /// A mock app with the updater configured like the real one
    /// (`requireSignedVersion`), pinned to the fixture's key.
    fn app() -> tauri::App<tauri::test::MockRuntime> {
        let key = base64::engine::general_purpose::STANDARD
            .encode(std::fs::read(fixture("test-key.pub")).unwrap());
        let mut ctx = tauri::test::mock_context(tauri::test::noop_assets());
        ctx.config_mut().version = Some("0.1.0".into());
        ctx.config_mut().plugins.0.insert(
            "updater".into(),
            serde_json::json!({
                "endpoints": ["https://example.invalid/latest.json"],
                "pubkey": "",
                "requireSignedVersion": true,
            }),
        );
        tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().pubkey(key).build())
            .build(ctx)
            .unwrap()
    }

    fn manifest(version: &str, sig: &str) -> serde_json::Value {
        serde_json::json!({
            "version": version,
            "pub_date": "2026-11-14T00:00:00Z",
            "platforms": {
                "linux-x86_64": { "url": "https://example.invalid/p.AppImage", "signature": sig }
            }
        })
    }

    /// The shipped configuration requires the version in the signature
    /// (`restore_update` in the test below forces it on, so check the file).
    #[test]
    fn the_shipped_config_requires_signed_versions_from_the_releases_repo() {
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let updater = &conf["plugins"]["updater"];
        let parsed: tauri_plugin_updater::Config = serde_json::from_value(updater.clone()).unwrap();
        assert!(parsed.require_signed_version);
        assert!(!parsed.allow_downgrades);
        // The stable manifest's two places, the project's host first.
        assert_eq!(
            updater["endpoints"],
            serde_json::json!(super::endpoints(super::Channel::Stable))
        );
        assert_eq!(
            updater["endpoints"],
            serde_json::json!([
                "https://releases.batonly.ai/latest.json",
                "https://github.com/rehatch-ai/batonly-releases/releases/latest/download/latest.json"
            ])
        );
        assert!(
            super::PACKAGE_PREFIX.starts_with("https://github.com/rehatch-ai/batonly-releases/")
        );
    }

    /// Each channel has its own fixed manifest, asked for on the project's
    /// host first and then in the releases repository, and the URLs carry
    /// nothing about the install: no query, no fragment, no
    /// `{{current_version}}`/`{{target}}`/`{{arch}}` variables the plugin
    /// would fill in.
    #[test]
    fn each_channel_has_a_fixed_manifest_asked_for_in_two_places() {
        use super::{Channel, endpoints};
        assert_eq!(
            endpoints(Channel::Stable),
            [
                "https://releases.batonly.ai/latest.json",
                "https://github.com/rehatch-ai/batonly-releases/releases/latest/download/latest.json"
            ]
        );
        assert_eq!(
            endpoints(Channel::Beta),
            [
                "https://releases.batonly.ai/latest-beta.json",
                "https://github.com/rehatch-ai/batonly-releases/releases/download/beta/latest-beta.json"
            ]
        );
        for channel in [Channel::Stable, Channel::Beta] {
            let [first, fallback] = endpoints(channel).map(|url| {
                let parsed = tauri::Url::parse(url).unwrap();
                // As written: the redirect rule compares these strings.
                assert_eq!(parsed.as_str(), url);
                assert_eq!(parsed.scheme(), "https");
                assert_eq!((parsed.query(), parsed.fragment()), (None, None));
                assert!(!url.contains('{'), "{channel:?}");
                parsed
            });
            assert_eq!(first.host_str(), Some("releases.batonly.ai"));
            assert_eq!(fallback.host_str(), Some("github.com"));
            assert!(
                fallback
                    .path()
                    .starts_with("/rehatch-ai/batonly-releases/releases/")
            );
        }
        assert_eq!(Channel::Stable.as_str(), "stable");
        assert_eq!(Channel::Beta.as_str(), "beta");
        // Built without BATONLY_UPDATE_CHANNEL (or with `stable`): stable.
        let expected = match option_env!("BATONLY_UPDATE_CHANNEL") {
            Some("beta") => Channel::Beta,
            _ => Channel::Stable,
        };
        assert_eq!(Channel::BUILT, expected);
    }

    /// The check asks exactly the build's channel's manifest URL
    /// (`channel_endpoints`, which `newer` fetches from and `updater` also
    /// passes to the plugin's `.endpoints(…)`), and the plugin accepts it.
    /// The requests are the app's own (`fetch::get_bounded`): an `Accept`
    /// header and a fixed user agent, nothing else.
    #[test]
    fn the_app_s_updater_is_given_the_channel_endpoint() {
        assert_eq!(
            super::channel_endpoints().unwrap(),
            super::endpoints(super::Channel::BUILT)
                .map(|url| tauri::Url::parse(url).unwrap())
                .to_vec()
        );
        assert_ne!(
            super::channel_endpoints().unwrap()[0].as_str(),
            "https://example.invalid/latest.json",
            "not the configuration's endpoint"
        );
        let app = app();
        let keys = key_set(&[&fixture_key(), &other_key()]);
        let updaters = super::updaters(app.handle(), keys).unwrap();
        assert_eq!(updaters.keys.len(), 2, "one per key");
        assert!(updaters.reader().is_ok());
    }

    /// The app trusts the key set `batonly update` trusts: the current key
    /// is `scripts/release/minisign.pub`, and the standby key, when there
    /// is one, `minisign-next.pub`. The plugin is given a key as base64 of
    /// its `minisign.pub` file. A build without `minisign.pub` has no
    /// updater.
    #[test]
    fn the_embedded_keys_are_the_release_keys() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/release");
        match std::fs::read_to_string(dir.join("minisign.pub")) {
            Ok(current) => {
                let keys = super::release_keys().expect("a key file, an updater");
                assert_eq!(
                    keys.public_key_file(keys.current()),
                    Some(current.as_str()),
                    "the file as written, one line ending each"
                );
                let next = std::fs::read_to_string(dir.join("minisign-next.pub")).ok();
                assert_eq!(
                    keys.standby().and_then(|id| keys.public_key_file(id)),
                    next.as_deref()
                );
                assert_eq!(
                    super::plugin_key(keys, keys.current()),
                    Some(base64::engine::general_purpose::STANDARD.encode(current))
                );
            }
            Err(_) => assert!(super::release_keys().is_none(), "no key file, no updater"),
        }
    }

    /// The manifest's `signature` for the fixture payload: `payload.bin.sig`
    /// as `updater.py` signs a stable package, `payload-beta.bin.sig` as it
    /// signs a beta one (`BATONLY_UPDATE_CHANNEL=beta`: the same comment
    /// plus `\tchannel:beta`). Both by a throwaway key, whose public half
    /// is `test-key.pub`.
    fn fixture_sig(name: &str) -> String {
        std::fs::read_to_string(fixture(name))
            .unwrap()
            .trim()
            .to_owned()
    }

    /// The signature file inside a manifest `signature`, and back.
    fn sig_text(sig: &str) -> String {
        String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(sig)
                .unwrap(),
        )
        .unwrap()
    }
    fn sig_b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    /// A stable build takes only packages signed with no channel; a beta
    /// build takes those too (graduation) and `channel:beta`.
    #[test]
    fn a_stable_build_refuses_a_package_signed_for_beta() {
        use super::{Channel, signed_channel_ok};
        let stable = fixture_sig("payload.bin.sig");
        let beta = fixture_sig("payload-beta.bin.sig");
        assert!(
            sig_text(&stable).contains("\tversion:1.2.3\n"),
            "no channel field"
        );
        assert!(sig_text(&beta).contains("\tversion:1.2.3\tchannel:beta\n"));

        assert_eq!(signed_channel_ok(Channel::Stable, &stable), Ok(()));
        let refused = signed_channel_ok(Channel::Stable, &beta).unwrap_err();
        assert!(refused.contains("beta channel"), "{refused}");

        assert_eq!(signed_channel_ok(Channel::Beta, &stable), Ok(()));
        assert_eq!(signed_channel_ok(Channel::Beta, &beta), Ok(()));
    }

    /// Only the exact field counts, wherever it stands in the comment; any
    /// other channel, or the field twice, is refused on both channels.
    #[test]
    fn the_channel_is_read_from_the_trusted_comment_fields() {
        use super::{Channel, signed_channel_ok};
        let beta = sig_text(&fixture_sig("payload-beta.bin.sig"));
        let with = |fields: &str| sig_b64(&beta.replace("\tchannel:beta\n", fields));
        for (fields, stable_ok, beta_ok) in [
            ("\n", true, true),
            ("\tchannel:beta\n", false, true),
            // Not the field: a longer key, another case, a value that only starts like it.
            ("\tnotchannel:beta\n", true, true),
            ("\tChannel:beta\n", true, true),
            ("\tchannel:beta2\n", false, false),
            ("\tchannel:Beta\n", false, false),
            ("\tchannel:stable\n", false, false),
            ("\tchannel:\n", false, false),
            ("\tchannel:beta\tchannel:beta\n", false, false),
            ("\tchannel:beta\tchannel:stable\n", false, false),
        ] {
            let sig = with(fields);
            assert_eq!(
                signed_channel_ok(Channel::Stable, &sig).is_ok(),
                stable_ok,
                "stable, {fields:?}"
            );
            assert_eq!(
                signed_channel_ok(Channel::Beta, &sig).is_ok(),
                beta_ok,
                "beta, {fields:?}"
            );
        }
        // The field first in the comment is still found.
        let first = sig_b64(
            &beta
                .replace("\tchannel:beta\n", "\n")
                .replace("trusted comment: ", "trusted comment: channel:beta\t"),
        );
        assert!(signed_channel_ok(Channel::Stable, &first).is_err());
        assert!(signed_channel_ok(Channel::Beta, &first).is_ok());
        // The untrusted comment (line 1, not signed) names no channel.
        let untrusted = sig_b64(&sig_text(&fixture_sig("payload.bin.sig")).replace(
            "untrusted comment: ",
            "untrusted comment: channel:beta\tchannel:beta ",
        ));
        assert_eq!(signed_channel_ok(Channel::Stable, &untrusted), Ok(()));
    }

    /// A signature that can't be read is refused, on both channels, before
    /// anything is downloaded.
    #[test]
    fn a_malformed_signature_is_refused() {
        use super::{Channel, signed_channel_ok};
        let good = sig_text(&fixture_sig("payload.bin.sig"));
        let lines: Vec<&str> = good.lines().collect();
        let bad = [
            String::new(),
            "not base64!".to_owned(),
            // Base64, but not UTF-8.
            base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe, 0xfd]),
            // Base64 of text that isn't a signature file.
            sig_b64("channel:stable"),
            // The signature file itself, not base64 of it.
            good.clone(),
            // No trusted comment and global signature.
            sig_b64(&lines[..2].join("\n")),
            // Line 3 isn't a trusted comment.
            sig_b64(&good.replace("trusted comment: ", "comment: ")),
            // A truncated signature line.
            sig_b64(&good.replace(lines[1], &lines[1][..40])),
        ];
        for sig in &bad {
            for channel in [Channel::Stable, Channel::Beta] {
                let refused = signed_channel_ok(channel, sig).unwrap_err();
                assert!(refused.contains("can't be read"), "{channel:?}: {sig:?}");
            }
        }
    }

    /// Why the unverified read in `signed_channel_ok` is sound: the plugin
    /// verifies the download against the same signature string, and the
    /// release key's global signature covers the trusted comment. A beta
    /// package's signature verifies as signed (the plugin ignores the extra
    /// field), and is refused by a stable build; with the channel field
    /// stripped or edited it passes the stable check, and then fails the
    /// plugin's verification, so it is never installed.
    #[test]
    fn stripping_the_channel_from_a_beta_signature_fails_verification() {
        use super::{Channel, signed_channel_ok};
        let app = app();
        let updater = app
            .handle()
            .updater_builder()
            .target("linux-x86_64")
            .build()
            .unwrap();
        let payload = std::fs::read(fixture("payload.bin")).unwrap();
        let update = |sig: &str| {
            updater
                .restore_update(manifest("1.2.3", sig))
                .unwrap()
                .expect("1.2.3 is newer than 0.1.0")
        };

        let beta = fixture_sig("payload-beta.bin.sig");
        update(&beta).verify(&payload).unwrap();
        assert!(signed_channel_ok(Channel::Stable, &beta).is_err());

        for edited in ["\n", "\tchannel:stable\n", "\tchannel:\n", "\tx:beta\n"] {
            let forged = sig_b64(&sig_text(&beta).replace("\tchannel:beta\n", edited));
            assert_ne!(forged, beta);
            assert!(update(&forged).verify(&payload).is_err(), "{edited:?}");
        }
        // The stable package's own signature can't be dressed up either way.
        let stable = fixture_sig("payload.bin.sig");
        update(&stable).verify(&payload).unwrap();
        let forged = sig_b64(
            &sig_text(&stable).replace("\tversion:1.2.3\n", "\tversion:1.2.3\tchannel:beta\n"),
        );
        assert!(update(&forged).verify(&payload).is_err());
    }

    /// The fixture app's updater, for the Linux entry of a manifest.
    fn linux_updater(app: &tauri::App<tauri::test::MockRuntime>) -> tauri_plugin_updater::Updater {
        app.handle()
            .updater_builder()
            .target("linux-x86_64")
            .build()
            .unwrap()
    }

    /// A manifest offering 1.2.3 with the fixture's signature and the
    /// package at `url`, padded with spaces (still JSON) to `len` bytes.
    fn manifest_bytes(url: &str, len: Option<u64>) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "version": "1.2.3",
            "pub_date": "2026-11-14T00:00:00Z",
            "platforms": {
                "linux-x86_64": { "url": url, "signature": fixture_sig("payload.bin.sig") }
            }
        }))
        .unwrap();
        if let Some(len) = len {
            let len = usize::try_from(len).unwrap();
            assert!(bytes.len() <= len);
            bytes.resize(len, b' ');
        }
        bytes
    }

    /// An endpoint in the releases repository's place: not the project's
    /// host.
    fn github(url: &str) -> super::Endpoint {
        super::Endpoint {
            url: tauri::Url::parse(url).unwrap(),
            feed_host: None,
        }
    }

    /// An endpoint in the project's host's place, with a short time limit.
    fn feed_host(url: &str) -> super::Endpoint {
        super::Endpoint {
            url: tauri::Url::parse(url).unwrap(),
            feed_host: Some(std::time::Duration::from_secs(1)),
        }
    }

    fn urls(server: &Server, paths: &[&str]) -> Vec<super::Endpoint> {
        paths.iter().map(|path| github(&server.url(path))).collect()
    }

    fn check(
        app: &tauri::App<tauri::test::MockRuntime>,
        client: &reqwest::Client,
        endpoints: &[super::Endpoint],
    ) -> Result<Option<String>, super::UpdateError> {
        let keys = key_set(&[&other_key()]);
        let (updaters, trust) = (linux_updaters(app, keys), fresh(keys));
        let look = lookup(&updaters, client, endpoints, super::PACKAGE_PREFIX, trust);
        tauri::async_runtime::block_on(super::offered(&look)).map(|found| {
            found
                .filter(|found| found.newer)
                .map(|found| found.update.version)
        })
    }

    /// A stable build's check with `updaters` and `client` on `endpoints`,
    /// taking packages from under `packages` signed by a key `trust` holds.
    fn lookup<'a>(
        updaters: &'a super::Updaters,
        client: &'a reqwest::Client,
        endpoints: &'a [super::Endpoint],
        packages: &'a str,
        trust: &'a super::Trust<'a>,
    ) -> super::Lookup<'a> {
        super::Lookup {
            updaters,
            client,
            endpoints,
            build: super::Channel::Stable,
            packages,
            trust,
        }
    }

    /// "Now" in these tests: shortly after the fixtures were signed
    /// (`timestamp:1794587655`).
    const NOW: u64 = 1_794_600_000;

    /// The key set of the `minisign.pub` files `keys` (each as the plugin
    /// takes a key: base64 of the file), current first. Leaked: a test's
    /// [`super::Trust`] borrows it.
    fn key_set(keys: &[&str]) -> &'static super::ReleaseKeys {
        let mut text = String::new();
        for key in keys {
            let file = base64::engine::general_purpose::STANDARD
                .decode(key)
                .unwrap();
            text.push_str(String::from_utf8(file).unwrap().trim_end());
            text.push('\n');
        }
        Box::leak(Box::new(super::ReleaseKeys::parse(&text).unwrap()))
    }

    /// `keys` with nothing seen yet, at [`NOW`]. Leaked, as [`key_set`].
    fn fresh(keys: &'static super::ReleaseKeys) -> &'static super::Trust<'static> {
        Box::leak(Box::new(super::Trust::fresh(keys, NOW)))
    }

    /// The fixture app's updaters for `keys`, for the Linux entry of a
    /// manifest.
    fn linux_updaters(
        app: &tauri::App<tauri::test::MockRuntime>,
        keys: &super::ReleaseKeys,
    ) -> super::Updaters {
        super::updaters_with(app.handle(), keys, |builder| {
            Ok(builder.target("linux-x86_64"))
        })
        .unwrap()
    }

    /// The fixture key's ID, `test-key.pub`'s.
    fn fixture_id() -> super::KeyId {
        key_set(&[&fixture_key()]).current()
    }

    /// [`other_key`]'s ID.
    fn other_id() -> super::KeyId {
        super::KeyId::parse("0B0B0B0B0B0B0B0B").unwrap()
    }

    /// The fixture's release key (`test-key.pub`), as `pubkey` gives a key:
    /// the one the fixture signatures are made with and the mock app's
    /// updater verifies packages against.
    fn fixture_key() -> String {
        base64::engine::general_purpose::STANDARD
            .encode(std::fs::read(fixture("test-key.pub")).unwrap())
    }

    /// Another key, made here, so tests can sign trusted comments of their
    /// own: its secret half, and its key id.
    fn other_signer() -> (ed25519_dalek::SigningKey, [u8; 8]) {
        (ed25519_dalek::SigningKey::from_bytes(&[7; 32]), [0x0b; 8])
    }

    /// [`other_signer`]'s public half, as `pubkey` gives a key.
    fn other_key() -> String {
        let (secret, id) = other_signer();
        let mut bin = b"Ed".to_vec();
        bin.extend_from_slice(&id);
        bin.extend_from_slice(&secret.verifying_key().to_bytes());
        let b64 = &base64::engine::general_purpose::STANDARD;
        b64.encode(format!(
            "untrusted comment: minisign public key 0B0B0B0B0B0B0B0B\n{}\n",
            b64.encode(bin)
        ))
    }

    /// The signature file `text` (its trusted comment as it stands), as the
    /// manifest's base64, with key id `id` and its global signature made
    /// by `secret`. The package's signature in it is left as it was.
    fn signed_with(text: &str, secret: &ed25519_dalek::SigningKey, id: [u8; 8]) -> String {
        use ed25519_dalek::Signer as _;
        let b64 = &base64::engine::general_purpose::STANDARD;
        let lines: Vec<&str> = text.lines().collect();
        let mut first = b64.decode(lines[1]).unwrap();
        first[2..10].copy_from_slice(&id);
        let comment = lines[2].strip_prefix("trusted comment: ").unwrap();
        let mut message = first[10..].to_vec();
        message.extend_from_slice(comment.as_bytes());
        let global = secret.sign(&message).to_bytes();
        sig_b64(&format!(
            "{}\n{}\n{}\n{}\n",
            lines[0],
            b64.encode(&first),
            lines[2],
            b64.encode(global)
        ))
    }

    /// `text` signed by [`other_signer`], as a release signature under
    /// [`other_key`].
    fn by_other(text: &str) -> String {
        let (secret, id) = other_signer();
        signed_with(text, &secret, id)
    }

    fn offered_from(
        app: &tauri::App<tauri::test::MockRuntime>,
        server: &Server,
        paths: &[&str],
    ) -> Result<Option<String>, super::UpdateError> {
        check(app, &client(), &urls(server, paths))
    }

    const TOO_LARGE_MANIFEST: super::UpdateError = super::UpdateError::TooLarge {
        what: "manifest",
        limit: MANIFEST_MAX,
    };

    /// A manifest of exactly the limit is read and its update offered; one
    /// byte more is refused, whether the server announces the size or not,
    /// and so is one that never ends.
    #[test]
    fn a_manifest_at_the_limit_is_read_and_a_larger_one_is_refused() {
        let app = app();
        let package = "https://example.invalid/p.AppImage";
        let at = manifest_bytes(package, Some(MANIFEST_MAX));
        let over = manifest_bytes(package, Some(MANIFEST_MAX + 1));
        let server = Server::start([
            ("/small.json", Reply::Sized(manifest_bytes(package, None))),
            ("/at.json", Reply::Sized(at.clone())),
            ("/at-chunked.json", Reply::Chunked(at)),
            ("/over.json", Reply::Sized(over.clone())),
            ("/over-chunked.json", Reply::Chunked(over)),
            ("/endless.json", Reply::Endless),
        ]);
        for path in ["/small.json", "/at.json", "/at-chunked.json"] {
            assert_eq!(
                offered_from(&app, &server, &[path]),
                Ok(Some("1.2.3".to_owned())),
                "{path}"
            );
        }
        for path in ["/over.json", "/over-chunked.json", "/endless.json"] {
            assert_eq!(
                offered_from(&app, &server, &[path]),
                Err(TOO_LARGE_MANIFEST),
                "{path}"
            );
        }
    }

    /// The endpoints are asked in order: one that fails, is too large or
    /// isn't a manifest is passed over for the next; "nothing to offer"
    /// ends the check; and when none is usable the last failure is the
    /// error.
    #[test]
    fn the_endpoints_are_asked_in_order() {
        let app = app();
        let package = "https://example.invalid/p.AppImage";
        let mut older = manifest_bytes(package, None);
        older = String::from_utf8(older)
            .unwrap()
            .replace("1.2.3", "0.0.9")
            .into_bytes();
        let server = Server::start([
            ("/good.json", Reply::Sized(manifest_bytes(package, None))),
            ("/older.json", Reply::Sized(older)),
            ("/broken", Reply::Status(500)),
            ("/not-json", Reply::Sized(b"<html>".to_vec())),
            (
                "/not-a-manifest",
                Reply::Sized(b"{\"version\": 7}".to_vec()),
            ),
            ("/over.json", Reply::Announces(MANIFEST_MAX + 1)),
            ("/nothing", Reply::Status(204)),
        ]);
        let newer = Ok(Some("1.2.3".to_owned()));
        for first in [
            "/broken",
            "/missing",
            "/not-json",
            "/not-a-manifest",
            "/over.json",
        ] {
            assert_eq!(
                offered_from(&app, &server, &[first, "/good.json"]),
                newer,
                "{first}"
            );
        }
        // The first usable one decides, also when it offers nothing newer.
        assert_eq!(
            offered_from(&app, &server, &["/good.json", "/broken"]),
            newer
        );
        assert_eq!(
            offered_from(&app, &server, &["/older.json", "/good.json"]),
            Ok(None)
        );
        assert_eq!(
            offered_from(&app, &server, &["/nothing", "/good.json"]),
            Ok(None)
        );
        // None usable: the last failure.
        assert_eq!(
            offered_from(&app, &server, &["/not-json", "/over.json"]),
            Err(TOO_LARGE_MANIFEST)
        );
        let unreadable = offered_from(&app, &server, &["/over.json", "/not-json"]).unwrap_err();
        assert!(
            unreadable.to_string().contains("can't be read"),
            "{unreadable}"
        );
        assert_eq!(
            offered_from(&app, &server, &["/over.json", "/missing"]),
            Err(TOO_LARGE_MANIFEST),
            "a missing manifest doesn't hide an earlier failure"
        );
    }

    /// Before the first release is published the manifest is not there:
    /// the project's host redirects to the releases repository, which
    /// answers `404`, and so does the fallback. The check then fails as it
    /// did when the plugin's own check asked the one GitHub endpoint, in
    /// the same words, on one endpoint or on both; the window's check
    /// ignores that failure, and the background check only logs it.
    #[test]
    fn a_missing_manifest_fails_the_check_in_the_plugin_s_words() {
        let app = app();
        let server = Server::start([("/broken", Reply::Status(500))]);
        let not_found =
            super::UpdateError::Other(tauri_plugin_updater::Error::ReleaseNotFound.to_string());
        assert_eq!(
            not_found.to_string(),
            "Could not fetch a valid release JSON from the remote"
        );
        for paths in [
            &["/missing"][..],
            &["/missing", "/also-missing"],
            &["/broken", "/missing"],
        ] {
            assert_eq!(
                offered_from(&app, &server, paths),
                Err(not_found.clone()),
                "{paths:?}"
            );
        }
        assert_eq!(server.sent(), 0);

        // As it is served today: the first endpoint redirects to a file
        // that is not there, and the fallback is that same missing file.
        let host = Server::start([("/latest.json", Reply::Redirect(server.url("/missing")))]);
        for first in [
            github(&host.url("/latest.json")),
            feed_host(&host.url("/latest.json")),
        ] {
            let endpoints = [first, github(&server.url("/missing"))];
            assert_eq!(check(&app, &client(), &endpoints), Err(not_found.clone()));
        }
    }

    /// The whole path short of installing: the manifest is fetched and
    /// read, the package it names is fetched with the package's limit, and
    /// the plugin verifies those bytes against the manifest's signature. A
    /// package that announces more than the limit is refused unread.
    #[test]
    fn the_package_is_fetched_with_its_limit_and_then_verified() {
        let app = app();
        let payload = std::fs::read(fixture("payload.bin")).unwrap();
        let files = Server::start([
            ("/p.AppImage", Reply::Chunked(payload.clone())),
            ("/big.AppImage", Reply::Announces(PACKAGE_MAX + 1)),
        ]);
        let feed = Server::start([
            (
                "/latest.json",
                Reply::Sized(manifest_bytes(&files.url("/p.AppImage"), None)),
            ),
            (
                "/big.json",
                Reply::Sized(manifest_bytes(&files.url("/big.AppImage"), None)),
            ),
        ]);
        let update_at = |path: &str| {
            let keys = key_set(&[&fixture_key()]);
            let (updaters, client, endpoints) =
                (linux_updaters(&app, keys), client(), urls(&feed, &[path]));
            let look = lookup(
                &updaters,
                &client,
                &endpoints,
                super::PACKAGE_PREFIX,
                fresh(keys),
            );
            tauri::async_runtime::block_on(super::offered(&look))
                .unwrap()
                .expect("1.2.3 is newer than 0.1.0")
                .update
        };

        let update = update_at("/latest.json");
        let bytes = tauri::async_runtime::block_on(super::package(&client(), &update)).unwrap();
        assert_eq!(bytes, payload);
        update.verify(&bytes).unwrap();

        let big = update_at("/big.json");
        let refused = tauri::async_runtime::block_on(super::package(&client(), &big)).unwrap_err();
        assert_eq!(
            super::UpdateError::from(refused),
            super::UpdateError::TooLarge {
                what: "package",
                limit: PACKAGE_MAX
            }
        );
        assert_eq!(files.sent(), payload.len() as u64);
    }

    /// The app's own clients (`https` only, with the check's and the
    /// download's time limits) can be built. The package's download has a
    /// total limit as well as the stall limit, long enough for a slow link.
    #[test]
    fn the_app_s_clients_build() {
        assert!(super::manifest_client().is_ok());
        assert!(super::package_client().is_ok());
        assert_eq!(super::PACKAGE_TIMEOUT, std::time::Duration::from_secs(7200));
        assert!(super::PACKAGE_TIMEOUT > super::STALL);
    }

    /// Installs run one at a time: a second call while one runs is refused
    /// with its own error, from this thread or another, and once the first
    /// ends (an error returns it) the next may run.
    #[test]
    fn installs_run_one_at_a_time() {
        use super::{OneAtATime, UpdateError};
        static FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let first = OneAtATime::take(&FLAG).unwrap();
        assert_eq!(
            OneAtATime::take(&FLAG).unwrap_err(),
            UpdateError::InstallRunning
        );
        let elsewhere = std::thread::spawn(|| OneAtATime::take(&FLAG).map(drop))
            .join()
            .unwrap();
        assert_eq!(elsewhere, Err(UpdateError::InstallRunning));
        drop(first);
        let again = OneAtATime::take(&FLAG).unwrap();
        drop(again);

        // Many at once: exactly one gets through.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let held: Vec<_> = (0..8)
            .map(|_| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    OneAtATime::take(&FLAG)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert_eq!(held.iter().filter(|r| r.is_ok()).count(), 1);
        drop(held);
        assert!(OneAtATime::take(&FLAG).is_ok());
    }

    /// A redirect a manifest request may follow: from the project's host
    /// only to that channel's file in the releases repository, from there
    /// only where GitHub serves release files, and nothing else.
    #[test]
    fn a_manifest_request_follows_only_its_own_redirects() {
        use super::fetch::feed_redirect_allowed;
        use super::{Channel, endpoints};
        use std::slice::from_ref;
        let url = |s: &str| tauri::Url::parse(s).unwrap();
        let [stable, stable_github] = endpoints(Channel::Stable).map(url);
        let [beta, beta_github] = endpoints(Channel::Beta).map(url);
        let tagged = url(
            "https://github.com/rehatch-ai/batonly-releases/releases/download/v1.2.3/latest.json",
        );
        let asset = url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/latest.json?sig=x",
        );

        // The chain as it is served: host, releases repository, the tagged
        // release, GitHub's asset host.
        assert!(feed_redirect_allowed(from_ref(&stable), &stable_github));
        assert!(feed_redirect_allowed(from_ref(&beta), &beta_github));
        let mut chain = vec![stable.clone(), stable_github.clone()];
        assert!(feed_redirect_allowed(&chain, &tagged));
        chain.push(tagged.clone());
        assert!(feed_redirect_allowed(&chain, &asset));
        // The fallback endpoint's own chain.
        assert!(feed_redirect_allowed(from_ref(&stable_github), &asset));

        // From the project's host: not the other channel's file, another
        // path or repository, another host, plain http, or its own paths.
        for to in [
            beta_github.as_str(),
            tagged.as_str(),
            asset.as_str(),
            "https://github.com/rehatch-ai/batonly-releases/releases/latest/download/latest.json?x=1",
            "https://github.com/sammyhuang/batonly/releases/latest/download/latest.json",
            "http://github.com/rehatch-ai/batonly-releases/releases/latest/download/latest.json",
            "https://example.com/latest.json",
            "https://releases.batonly.ai/latest.json",
            "https://releases.batonly.ai/other.json",
        ] {
            assert!(!feed_redirect_allowed(from_ref(&stable), &url(to)), "{to}");
        }
        assert!(!feed_redirect_allowed(from_ref(&beta), &stable_github));
        // From GitHub: nowhere but its release hosts, and never back.
        for to in [
            "https://example.com/latest.json",
            "https://releases.batonly.ai/latest.json",
            "http://github.com/rehatch-ai/batonly-releases/releases/download/v1.2.3/latest.json",
            "https://github.com/sammyhuang/batonly/releases/download/v1.2.3/latest.json",
        ] {
            assert!(
                !feed_redirect_allowed(from_ref(&stable_github), &url(to)),
                "{to}"
            );
        }
        // From anywhere else (or from nowhere), nothing.
        let other = url("https://releases.batonly.ai/other.json");
        assert!(!feed_redirect_allowed(&[other], &stable_github));
        assert!(!feed_redirect_allowed(
            &[url("https://example.com/x")],
            &asset
        ));
        assert!(!feed_redirect_allowed(&[], &stable_github));
        // A chain that goes on and on ends.
        let long = vec![tagged.clone(); 7];
        assert!(!feed_redirect_allowed(&long, &asset));
    }

    /// The manifest client applies that rule: a redirect it may not follow
    /// fails that endpoint, and the next one is asked. (The local server is
    /// not a release host, so every redirect from it is one it may not
    /// follow; a client without the rule follows it.)
    #[test]
    fn a_redirect_the_manifest_may_not_follow_passes_to_the_next_endpoint() {
        let app = app();
        let package = "https://example.invalid/p.AppImage";
        let mut other = manifest_bytes(package, None);
        other = String::from_utf8(other)
            .unwrap()
            .replace("1.2.3", "7.7.7")
            .into_bytes();
        let server = Server::start([
            ("/good.json", Reply::Sized(manifest_bytes(package, None))),
            ("/other.json", Reply::Sized(other)),
        ]);
        let moved = Server::start([("/moved", Reply::Redirect(server.url("/other.json")))]);
        let endpoints = [
            github(&moved.url("/moved")),
            github(&server.url("/good.json")),
        ];
        let offered_with = |client: reqwest::Client| check(&app, &client, &endpoints).unwrap();
        assert_eq!(offered_with(client()), Some("7.7.7".to_owned()));
        assert_eq!(offered_with(feed_client()), Some("1.2.3".to_owned()));
    }

    /// The check's endpoints: the project's host first, given the command
    /// line's time limit for it, then the releases repository with the
    /// check's own.
    #[test]
    fn the_feed_host_is_given_the_command_line_s_time_limit() {
        let endpoints = super::check_endpoints().unwrap();
        assert_eq!(endpoints.len(), 2);
        assert_eq!(
            endpoints[0].feed_host,
            Some(batonly_update::fetch::FEED_HOST_LIMIT)
        );
        assert_eq!(
            batonly_update::fetch::FEED_HOST_LIMIT,
            std::time::Duration::from_secs(30)
        );
        assert_eq!(endpoints[0].url.host_str(), Some("releases.batonly.ai"));
        assert_eq!(endpoints[1].feed_host, None);
        assert_eq!(endpoints[1].url.host_str(), Some("github.com"));
        for channel in [super::Channel::Stable, super::Channel::Beta] {
            let [first, fallback] = super::endpoints(channel)
                .map(|url| super::Endpoint::of(tauri::Url::parse(url).unwrap()));
            assert!(first.feed_host.is_some(), "{channel:?}");
            assert!(fallback.feed_host.is_none(), "{channel:?}");
        }
    }

    /// A releases repository offering 1.2.3 (installable) at
    /// `/latest.json` and nothing at `/none`, and a project's host with a
    /// path for each kind of answer it may give.
    fn repo_and_host() -> (Server, Server) {
        let ok = format!("{}v1.2.3/Batonly.AppImage", super::PACKAGE_PREFIX);
        // The fixture's comments, signed by the key the check is given
        // here ([`other_key`]): so each answer below is passed over for its
        // own reason, not for the key.
        let stable_text = sig_text(&fixture_sig("payload.bin.sig"));
        let stable = by_other(&stable_text);
        let beta = by_other(&sig_text(&fixture_sig("payload-beta.bin.sig")));
        // The stable comment naming another version, or none.
        let as_version = |fields: &str| by_other(&stable_text.replace("\tversion:1.2.3\n", fields));
        let signed_newer = as_version("\tversion:7.7.7\n");
        // A genuine signature's comment edited to name 999.0.0, its global
        // signature left as it was.
        let forged =
            sig_b64(&sig_text(&stable).replace("\tversion:1.2.3\n", "\tversion:999.0.0\n"));
        // A comment naming 7.7.7, with its global signature made by the
        // check's key but another key's id (the fixture's).
        let fixture_key_newer = {
            let fixture_text = sig_text(&fixture_sig("payload.bin.sig"));
            let edited = fixture_text.replace("\tversion:1.2.3\n", "\tversion:7.7.7\n");
            let (secret, _) = other_signer();
            let fixture_id = base64::engine::general_purpose::STANDARD
                .decode(fixture_text.lines().nth(1).unwrap())
                .unwrap()[2..10]
                .try_into()
                .unwrap();
            signed_with(&edited, &secret, fixture_id)
        };
        let linux = "linux-x86_64";
        let repo = Server::start([
            ("/latest.json", offer("1.2.3", linux, &ok, &stable)),
            ("/none", Reply::Status(204)),
        ]);
        let host = Server::start([
            ("/none", Reply::Status(204)),
            ("/older", offer("0.0.9", linux, &ok, &stable)),
            ("/same", offer("0.1.0", linux, &ok, &stable)),
            (
                "/outside",
                offer(
                    "7.7.7",
                    linux,
                    "https://example.invalid/p.AppImage",
                    &stable,
                ),
            ),
            ("/beta", offer("7.7.7", linux, &ok, &beta)),
            ("/bad-sig", offer("7.7.7", linux, &ok, "not base64!")),
            (
                "/other-platform",
                offer("7.7.7", "windows-x86_64", &ok, &stable),
            ),
            ("/not-json", Reply::Sized(b"<html>".to_vec())),
            ("/broken", Reply::Status(500)),
            ("/over", Reply::Announces(MANIFEST_MAX + 1)),
            ("/endless", Reply::Endless),
            ("/drip", Reply::Drip),
            ("/moved", Reply::Redirect(repo.url("/latest.json"))),
            // A newer version announced with a package signed as another.
            ("/mismatch", offer("999.0.0", linux, &ok, &stable)),
            (
                "/signed-v",
                offer("7.7.7", linux, &ok, &as_version("\tversion:v7.7.7\n")),
            ),
            (
                "/signed-none",
                offer("7.7.7", linux, &ok, &as_version("\n")),
            ),
            (
                "/signed-empty",
                offer("7.7.7", linux, &ok, &as_version("\tversion:\n")),
            ),
            ("/forged", offer("999.0.0", linux, &ok, &forged)),
            ("/other-key", offer("7.7.7", linux, &ok, &fixture_key_newer)),
            ("/newer", offer("7.7.7", linux, &ok, &signed_newer)),
        ]);
        (repo, host)
    }

    /// A manifest offering `version` for `target`, its package at
    /// `package` with the signature `sig`.
    fn offer(version: &str, target: &str, package: &str, sig: &str) -> Reply {
        Reply::Sized(
            serde_json::to_vec(&serde_json::json!({
                "version": version,
                "pub_date": "2026-11-14T00:00:00Z",
                "platforms": { target: { "url": package, "signature": sig } }
            }))
            .unwrap(),
        )
    }

    /// The project's host decides only with a newer update this build may
    /// install. Anything else it answers (nothing to offer, an older or
    /// the same version, an update from outside the releases repository or
    /// signed for the beta channel, a manifest that can't be read, an
    /// error, too much, a redirect it may not follow, no answer in time)
    /// is passed over, and the releases repository is asked.
    #[test]
    fn the_feed_host_decides_only_with_an_installable_newer_update() {
        use std::time::{Duration, Instant};
        let app = app();
        let (repo, host) = repo_and_host();
        let from_repo = github(&repo.url("/latest.json"));
        for path in [
            "/none",
            "/older",
            "/same",
            "/outside",
            "/beta",
            "/bad-sig",
            "/other-platform",
            "/not-json",
            "/broken",
            "/missing",
            "/over",
            "/endless",
            "/drip",
            "/moved",
            "/mismatch",
            "/signed-none",
            "/signed-empty",
            "/forged",
            "/other-key",
        ] {
            let started = Instant::now();
            assert_eq!(
                check(
                    &app,
                    &feed_client(),
                    &[feed_host(&host.url(path)), from_repo.clone()]
                ),
                Ok(Some("1.2.3".to_owned())),
                "{path}"
            );
            assert!(started.elapsed() < Duration::from_secs(10), "{path}");
        }
        // A newer update this build may install decides, signed as the
        // version it announces (with or without a `v`, as the plugin
        // takes it).
        for path in ["/newer", "/signed-v"] {
            assert_eq!(
                check(
                    &app,
                    &feed_client(),
                    &[feed_host(&host.url(path)), from_repo.clone()]
                ),
                Ok(Some("7.7.7".to_owned())),
                "{path}"
            );
        }
    }

    /// The version check itself: the first `version:` field of the trusted
    /// comment, less a leading `v`, must be the announced version; another
    /// version, none, or one that only starts the same is refused. The
    /// releases repository's update is held to it too, in `newer_from`.
    #[test]
    fn an_update_must_be_signed_as_the_version_it_announces() {
        use super::{Channel, installable};
        let app = app();
        let updater = linux_updater(&app);
        let ok = format!("{}v1.2.3/Batonly.AppImage", super::PACKAGE_PREFIX);
        let stable = sig_text(&fixture_sig("payload.bin.sig"));
        let key = fresh(key_set(&[&other_key()]));
        let installable = |build, update: &tauri_plugin_updater::Update, packages: &str, trust| {
            installable(build, update, packages, trust)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        let update = |version: &str, fields: &str| {
            let sig = by_other(&stable.replace("\tversion:1.2.3\n", fields));
            let manifest = serde_json::json!({
                "version": version,
                "platforms": { "linux-x86_64": { "url": ok, "signature": sig } }
            });
            updater.restore_update(manifest).unwrap().unwrap()
        };
        for (version, fields) in [
            ("1.2.3", "\tversion:1.2.3\n"),
            ("1.2.3", "\tversion:v1.2.3\n"),
            ("v1.2.3", "\tversion:1.2.3\n"),
            ("1.2.3-beta.1", "\tversion:1.2.3-beta.1\n"),
            ("1.2.3", "\tversion:1.2.3\tversion:9.9.9\n"),
        ] {
            assert_eq!(
                installable(
                    Channel::Stable,
                    &update(version, fields),
                    super::PACKAGE_PREFIX,
                    key
                ),
                Ok(()),
                "{version} {fields:?}"
            );
        }
        for (version, fields) in [
            ("999.0.0", "\tversion:1.2.3\n"),
            ("1.2.4", "\tversion:1.2.3\n"),
            ("1.2.3", "\tversion:1.2.30\n"),
            ("1.2.3", "\tversion:1.2\n"),
            ("1.2.3", "\tversion: 1.2.3\n"),
            ("1.2.3-beta.1", "\tversion:1.2.3\n"),
            ("1.2.3", "\tversion:9.9.9\tversion:1.2.3\n"),
            ("1.2.3", "\tversion:\n"),
            ("1.2.3", "\n"),
            ("1.2.3", "\tVersion:1.2.3\n"),
        ] {
            let refused = installable(
                Channel::Stable,
                &update(version, fields),
                super::PACKAGE_PREFIX,
                key,
            )
            .unwrap_err();
            assert!(
                refused.contains("ignored") && !refused.contains("release key"),
                "{version} {fields:?}: {refused}"
            );
        }
        // The message shows a bounded, escaped part of what was signed.
        let long = format!("\tversion:1.2.3{}\u{7}\n", "9".repeat(10_000));
        let refused = installable(
            Channel::Stable,
            &update("1.2.3", &long),
            super::PACKAGE_PREFIX,
            key,
        )
        .unwrap_err();
        assert!(refused.len() < 200, "{}", refused.len());
        assert!(
            refused.contains("1.2.3999") && refused.contains('…'),
            "{refused}"
        );
        let short = installable(
            Channel::Stable,
            &update("1.2.3", "\tversion:1.2\u{7}\n"),
            super::PACKAGE_PREFIX,
            key,
        )
        .unwrap_err();
        assert!(short.contains("\"1.2\\u{7}\"; ignored"), "{short}");
    }

    /// The trusted comment must be the release key's before the download:
    /// the signature's key id is the key's and minisign's global signature
    /// verifies under it. Genuine release signatures pass; an edited
    /// comment, another key id (a key this build doesn't hold), another
    /// key, a changed global signature, and anything that can't be read are
    /// refused, without a panic.
    #[test]
    fn the_comment_must_be_signed_by_the_release_key() {
        // With a set of the one key, and no key retired.
        let comment_signed_by = |key: &str, sig: &str| {
            super::comment_signed_by(key_set(&[key]), &[], sig)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        let unknown = |key: &str, sig: &str| {
            let refused = super::comment_signed_by(key_set(&[key]), &[], sig).unwrap_err();
            assert!(
                matches!(refused, super::UpdateError::KeyUnknown { .. }),
                "{refused}"
            );
        };
        let b64 = &base64::engine::general_purpose::STANDARD;
        let key = fixture_key();
        let stable = fixture_sig("payload.bin.sig");
        let beta = fixture_sig("payload-beta.bin.sig");
        assert_eq!(comment_signed_by(&key, &stable), Ok(()));
        assert_eq!(comment_signed_by(&key, &beta), Ok(()));
        let text = sig_text(&stable);
        let lines: Vec<&str> = text.lines().collect();
        let not_ours = |sig: &str| {
            let refused = comment_signed_by(&key, sig).unwrap_err();
            assert!(refused.contains("isn't the release key's"), "{refused}");
        };
        // An edited comment.
        for (from, to) in [
            ("\tversion:1.2.3\n", "\tversion:999.0.0\n"),
            ("\tversion:1.2.3\n", "\tversion:1.2.3\tchannel:beta\n"),
            ("timestamp:", "timestamp:1"),
        ] {
            let edited = text.replace(from, to);
            assert_ne!(edited, text);
            not_ours(&sig_b64(&edited));
        }
        // Another key id, the rest as it was: a key this build doesn't hold.
        let mut first = b64.decode(lines[1]).unwrap();
        first[2] ^= 1;
        unknown(&key, &sig_b64(&text.replace(lines[1], &b64.encode(&first))));
        // A changed global signature.
        let mut global = b64.decode(lines[3]).unwrap();
        global[0] ^= 1;
        not_ours(&sig_b64(&text.replace(lines[3], &b64.encode(&global))));
        // Signed by another key: under its own id (unknown here), and under
        // the release key's id.
        let (secret, id) = other_signer();
        let edited = text.replace("\tversion:1.2.3\n", "\tversion:999.0.0\n");
        unknown(&key, &signed_with(&edited, &secret, id));
        let release_id: [u8; 8] = b64.decode(lines[1]).unwrap()[2..10].try_into().unwrap();
        not_ours(&signed_with(&edited, &secret, release_id));
        // ...which that other key does vouch for.
        assert_eq!(
            comment_signed_by(&other_key(), &signed_with(&edited, &secret, id)),
            Ok(())
        );

        // A signature file with CRLF line ends reads as the plugin reads
        // it, and passes.
        let crlf = text.replace('\n', "\r\n");
        assert_ne!(crlf, text);
        assert_eq!(comment_signed_by(&key, &sig_b64(&crlf)), Ok(()));
        // The algorithm: release signatures are prehashed (`ED`, as the
        // fixtures are). A legacy `Ed` on the same genuine bytes (which the
        // global signature doesn't cover), or an unknown algorithm, is
        // refused.
        let with_alg = |alg: &[u8; 2]| {
            let mut first = b64.decode(lines[1]).unwrap();
            first[..2].copy_from_slice(alg);
            sig_b64(&text.replace(lines[1], &b64.encode(&first)))
        };
        assert_eq!(&b64.decode(lines[1]).unwrap()[..2], b"ED");
        assert_eq!(comment_signed_by(&key, &with_alg(b"ED")), Ok(()));
        for alg in [b"Ed", b"XX", b"ed", b"\0\0"] {
            let refused = comment_signed_by(&key, &with_alg(alg)).unwrap_err();
            assert!(refused.contains("can't be read"), "{alg:?}: {refused}");
        }
        // So is a legacy signature whose global signature does verify
        // (made here, under the other key).
        let (secret, _) = other_signer();
        let mut legacy = b64.decode(lines[1]).unwrap();
        legacy[..2].copy_from_slice(b"Ed");
        let legacy_text = text.replace(lines[1], &b64.encode(&legacy));
        let other_legacy = signed_with(&legacy_text, &secret, other_signer().1);
        assert!(
            comment_signed_by(&other_key(), &other_legacy)
                .unwrap_err()
                .contains("can't be read")
        );

        // Signatures that can't be read.
        let short_first = b64.encode(&b64.decode(lines[1]).unwrap()[..40]);
        let short_global = b64.encode(&b64.decode(lines[3]).unwrap()[..63]);
        let bad = [
            String::new(),
            "not base64!".to_owned(),
            "=".to_owned(),
            b64.encode([0xff, 0xfe, 0xfd]),
            sig_b64(""),
            sig_b64("\n\n\n\n"),
            sig_b64(&lines[..2].join("\n")),
            sig_b64(&lines[..3].join("\n")),
            sig_b64(&text.replace(lines[1], &short_first)),
            sig_b64(&text.replace(lines[3], &short_global)),
            sig_b64(&text.replace(lines[3], "not base64!")),
            sig_b64(&text.replace("trusted comment: ", "comment: ")),
            text.clone(),
        ];
        for sig in &bad {
            let refused = comment_signed_by(&key, sig).unwrap_err();
            assert!(refused.contains("can't be read"), "{sig:?}: {refused}");
        }
    }

    /// After the project's host is passed over, the releases repository's
    /// answer ends the check as it did before, and a failure on the host
    /// leaves none behind. In the releases repository's place, the same
    /// answers that the host's are passed over for decide.
    #[test]
    fn after_the_feed_host_the_releases_repository_decides() {
        let app = app();
        let (repo, host) = repo_and_host();
        assert_eq!(
            check(
                &app,
                &feed_client(),
                &[feed_host(&host.url("/none")), github(&repo.url("/none"))]
            ),
            Ok(None)
        );
        let not_found = Err(super::UpdateError::Other(super::NO_MANIFEST.into()));
        for path in ["/not-json", "/over", "/outside"] {
            assert_eq!(
                check(
                    &app,
                    &feed_client(),
                    &[feed_host(&host.url(path)), github(&repo.url("/missing"))]
                ),
                not_found,
                "{path}"
            );
        }
        let from_repo = github(&repo.url("/latest.json"));
        for path in ["/none", "/older"] {
            assert_eq!(
                check(
                    &app,
                    &feed_client(),
                    &[github(&host.url(path)), from_repo.clone()]
                ),
                Ok(None),
                "{path}"
            );
        }
    }

    /// With no endpoint after it (once the releases repository's fallback
    /// is dropped), the project's host's answer is taken as the releases
    /// repository's would be: `204` or the same or an older version is the
    /// quiet "no update", not a failure; a missing or unreadable manifest
    /// fails the check as before; a newer update is offered, and one this
    /// build may not install is then refused by the check.
    #[test]
    fn the_feed_host_alone_answers_as_the_releases_repository_did() {
        let app = app();
        let (_repo, host) = repo_and_host();
        let alone = |path: &str| check(&app, &feed_client(), &[feed_host(&host.url(path))]);
        for path in ["/none", "/same", "/older"] {
            assert_eq!(alone(path), Ok(None), "{path}");
        }
        let not_found = Err(super::UpdateError::Other(super::NO_MANIFEST.into()));
        assert_eq!(alone("/missing"), not_found);
        assert_eq!(alone("/broken"), not_found);
        assert_eq!(alone("/over"), Err(TOO_LARGE_MANIFEST));
        let unreadable = alone("/not-json").unwrap_err();
        assert!(
            unreadable.to_string().contains("can't be read"),
            "{unreadable}"
        );
        assert_eq!(alone("/newer"), Ok(Some("7.7.7".to_owned())));
        assert_eq!(alone("/mismatch"), Ok(Some("999.0.0".to_owned())));

        let keys = key_set(&[&other_key()]);
        let updaters = linux_updaters(&app, keys);
        let client = feed_client();
        let endpoints = [feed_host(&host.url("/mismatch"))];
        let look = lookup(
            &updaters,
            &client,
            &endpoints,
            super::PACKAGE_PREFIX,
            fresh(keys),
        );
        let refused = tauri::async_runtime::block_on(super::newer_from(&look))
            .err()
            .expect("refused");
        assert!(refused.to_string().contains("signed as"), "{refused}");
    }

    /// How many times `server` was asked for `path`.
    fn asked(server: &Server, path: &str) -> usize {
        let line = format!("GET {path} HTTP/1.1\r\n");
        server
            .heads()
            .iter()
            .filter(|head| head.starts_with(&line))
            .count()
    }

    /// A releases repository and a project's host whose manifests name
    /// packages on a third server, `files`: the fixture package at
    /// `/v1.2.3/p.AppImage`, a byte of it changed at `/v1.2.3/changed.AppImage`,
    /// nothing at `/v1.2.3/gone.AppImage`. The packages' place, in the role
    /// of [`super::PACKAGE_PREFIX`], is `files`' root.
    struct Install {
        repo: Server,
        host: Server,
        files: Server,
        payload: Vec<u8>,
    }

    impl Install {
        fn start() -> Self {
            let payload = std::fs::read(fixture("payload.bin")).unwrap();
            let mut changed = payload.clone();
            changed[0] ^= 1;
            let files = Server::start([
                ("/v1.2.3/p.AppImage", Reply::Sized(payload.clone())),
                ("/v1.2.3/changed.AppImage", Reply::Sized(changed)),
            ]);
            let sig = fixture_sig("payload.bin.sig");
            // A genuine signature's comment edited to name 999.0.0.
            let forged =
                sig_b64(&sig_text(&sig).replace("\tversion:1.2.3\n", "\tversion:999.0.0\n"));
            let linux = "linux-x86_64";
            let at = |name: &str| files.url(&format!("/v1.2.3/{name}"));
            let repo = Server::start([
                ("/good", offer("1.2.3", linux, &at("p.AppImage"), &sig)),
                (
                    "/changed",
                    offer("1.2.3", linux, &at("changed.AppImage"), &sig),
                ),
                (
                    "/mismatch",
                    offer("999.0.0", linux, &at("p.AppImage"), &sig),
                ),
                ("/none", Reply::Status(204)),
            ]);
            let host = Server::start([
                ("/good", offer("1.2.3", linux, &at("p.AppImage"), &sig)),
                (
                    "/mismatch",
                    offer("999.0.0", linux, &at("p.AppImage"), &sig),
                ),
                (
                    "/changed",
                    offer("1.2.3", linux, &at("changed.AppImage"), &sig),
                ),
                ("/gone", offer("1.2.3", linux, &at("gone.AppImage"), &sig)),
                (
                    "/forged",
                    offer("999.0.0", linux, &at("forged.AppImage"), &forged),
                ),
                ("/none", Reply::Status(204)),
            ]);
            Self {
                repo,
                host,
                files,
                payload,
            }
        }

        /// `fetch_verified` with the project's host's `host` path first
        /// (if any), then the releases repository's `repo` path (if any).
        fn run(
            &self,
            app: &tauri::App<tauri::test::MockRuntime>,
            host: Option<&str>,
            repo: Option<&str>,
        ) -> Result<(String, Vec<u8>), super::UpdateError> {
            let endpoints: Vec<super::Endpoint> = host
                .map(|path| feed_host(&self.host.url(path)))
                .into_iter()
                .chain(repo.map(|path| github(&self.repo.url(path))))
                .collect();
            self.run_with(app, key_set(&[&fixture_key()]), &endpoints)
        }

        /// `fetch_verified` on `endpoints`, trusting `keys`.
        fn run_with(
            &self,
            app: &tauri::App<tauri::test::MockRuntime>,
            keys: &'static super::ReleaseKeys,
            endpoints: &[super::Endpoint],
        ) -> Result<(String, Vec<u8>), super::UpdateError> {
            let (updaters, client) = (linux_updaters(app, keys), feed_client());
            let packages = self.files.url("/");
            let look = lookup(&updaters, &client, endpoints, &packages, fresh(keys));
            tauri::async_runtime::block_on(super::fetch_verified(
                &look,
                &super::fetch::testing::package_client(),
            ))
            .map(|(found, bytes)| (found.update.version, bytes))
        }
    }

    /// The project's host offering 999.0.0 with a package signed as 1.2.3
    /// no longer decides: the releases repository is asked, and its 1.2.3
    /// is fetched and verified. Nothing was fetched for 999.0.0.
    #[test]
    fn a_version_the_signature_doesn_t_name_falls_through_and_installs_the_repository_s() {
        let app = app();
        let s = Install::start();
        assert_eq!(
            s.run(&app, Some("/mismatch"), Some("/good")),
            Ok(("1.2.3".to_owned(), s.payload.clone()))
        );
        assert_eq!(asked(&s.host, "/mismatch"), 1);
        assert_eq!(asked(&s.repo, "/good"), 1);
        assert_eq!(asked(&s.files, "/v1.2.3/p.AppImage"), 1);
        assert_eq!(s.files.heads().len(), 1);

        // From the releases repository, the same mismatch is refused by the
        // check, before anything is fetched.
        let refused = s.run(&app, Some("/none"), Some("/mismatch")).unwrap_err();
        assert!(refused.to_string().contains("signed as"), "{refused}");
        assert_eq!(s.files.heads().len(), 1);
    }

    /// A genuine signature whose comment was edited to name 999.0.0 is not
    /// the release key's: the project's host doesn't decide with it, the
    /// releases repository's 1.2.3 is installed, and no package is fetched
    /// for 999.0.0.
    #[test]
    fn an_edited_comment_falls_through_with_no_extra_package_fetch() {
        let app = app();
        let s = Install::start();
        assert_eq!(
            s.run(&app, Some("/forged"), Some("/good")),
            Ok(("1.2.3".to_owned(), s.payload.clone()))
        );
        assert_eq!(asked(&s.host, "/forged"), 1);
        assert_eq!(asked(&s.repo, "/good"), 1);
        assert_eq!(asked(&s.files, "/v1.2.3/forged.AppImage"), 0);
        assert_eq!(s.files.heads().len(), 1, "only the repository's package");
    }

    /// When the project's host decided and its package doesn't verify or
    /// can't be fetched, the releases repository alone is asked once more,
    /// and its update installed. If that one fails too, that failure ends
    /// it: no further retry.
    #[test]
    fn a_feed_host_package_that_fails_retries_on_the_repository_once() {
        let app = app();
        for failing in ["/changed", "/gone"] {
            let s = Install::start();
            assert_eq!(
                s.run(&app, Some(failing), Some("/good")),
                Ok(("1.2.3".to_owned(), s.payload.clone())),
                "{failing}"
            );
            assert_eq!(asked(&s.host, failing), 1, "{failing}");
            assert_eq!(asked(&s.repo, "/good"), 1, "{failing}");
            assert_eq!(asked(&s.files, "/v1.2.3/p.AppImage"), 1, "{failing}");
            assert_eq!(s.files.heads().len(), 2, "{failing}");
        }

        // The releases repository's update fails as well: one retry, then
        // the failure.
        let s = Install::start();
        let failed = s.run(&app, Some("/changed"), Some("/changed")).unwrap_err();
        assert!(
            failed
                .to_string()
                .starts_with("Couldn't install the update"),
            "{failed}"
        );
        assert_eq!(asked(&s.host, "/changed"), 1);
        assert_eq!(asked(&s.repo, "/changed"), 1);
        assert_eq!(asked(&s.files, "/v1.2.3/changed.AppImage"), 2);

        // The releases repository has nothing newer on the retry: the
        // first failure stands.
        let s = Install::start();
        let failed = s.run(&app, Some("/changed"), Some("/none")).unwrap_err();
        assert!(
            failed
                .to_string()
                .starts_with("Couldn't install the update"),
            "{failed}"
        );
        assert_eq!(asked(&s.repo, "/none"), 1);
        assert_eq!(s.files.heads().len(), 1);

        // The project's host alone (no fallback left): nothing to retry.
        let s = Install::start();
        assert!(s.run(&app, Some("/changed"), None).is_err());
        assert_eq!(s.files.heads().len(), 1);
    }

    /// An update from the releases repository whose package doesn't verify
    /// is the failure: nothing is asked again, whether the project's host
    /// was passed over first or not.
    #[test]
    fn a_repository_package_that_fails_does_not_retry() {
        let app = app();
        for host in [Some("/none"), Some("/mismatch"), None] {
            let s = Install::start();
            let failed = s.run(&app, host, Some("/changed")).unwrap_err();
            assert!(
                failed
                    .to_string()
                    .starts_with("Couldn't install the update"),
                "{host:?}: {failed}"
            );
            assert_eq!(asked(&s.repo, "/changed"), 1, "{host:?}");
            assert_eq!(s.repo.heads().len(), 1, "{host:?}");
            assert_eq!(
                s.host.heads().len(),
                usize::from(host.is_some()),
                "{host:?}"
            );
            assert_eq!(s.files.heads().len(), 1, "{host:?}");
        }
        // And a good one installs, with nothing asked twice.
        let s = Install::start();
        assert_eq!(
            s.run(&app, Some("/none"), Some("/good")),
            Ok(("1.2.3".to_owned(), s.payload.clone()))
        );
        assert_eq!(s.repo.heads().len() + s.host.heads().len(), 2);
    }

    /// Wherever the manifest was read, the package must come from the
    /// releases repository: one on the project's host, or anywhere else,
    /// is refused before anything is downloaded.
    #[test]
    fn a_package_outside_the_releases_repository_is_refused() {
        use super::{Channel, installable};
        assert_eq!(
            super::PACKAGE_PREFIX,
            "https://github.com/rehatch-ai/batonly-releases/releases/download/"
        );
        let app = app();
        let updater = linux_updater(&app);
        let update_at = |package: &str| {
            let manifest: serde_json::Value =
                serde_json::from_slice(&manifest_bytes(package, None)).unwrap();
            updater.restore_update(manifest).unwrap().unwrap()
        };
        let ok = update_at(
            "https://github.com/rehatch-ai/batonly-releases/releases/download/v1.2.3/Batonly_1.2.3_amd64.AppImage",
        );
        let trust = fresh(key_set(&[&fixture_key()]));
        assert_eq!(
            installable(Channel::Stable, &ok, super::PACKAGE_PREFIX, trust).map(|s| s.signer),
            Ok(fixture_id())
        );
        for package in [
            "https://releases.batonly.ai/Batonly_1.2.3_amd64.AppImage",
            "https://releases.batonly.ai/rehatch-ai/batonly-releases/releases/download/v1.2.3/Batonly_1.2.3_amd64.AppImage",
            "https://releases.batonly.ai/latest.json",
            "http://github.com/rehatch-ai/batonly-releases/releases/download/v1.2.3/Batonly_1.2.3_amd64.AppImage",
            "https://github.com/sammyhuang/batonly/releases/download/v1.2.3/Batonly_1.2.3_amd64.AppImage",
            "https://release-assets.githubusercontent.com/x/Batonly_1.2.3_amd64.AppImage",
            "https://example.invalid/p.AppImage",
        ] {
            let refused = installable(
                Channel::Stable,
                &update_at(package),
                super::PACKAGE_PREFIX,
                trust,
            )
            .unwrap_err()
            .to_string();
            assert!(refused.contains("points outside"), "{package}: {refused}");
        }
    }

    /// The marker the release scripts look for names this build's channel,
    /// and the scripts look for the same string.
    #[test]
    fn the_build_marker_names_the_channel_and_the_scripts_know_it() {
        assert_eq!(
            super::BUILD_MARKER,
            format!("batonly-update-channel:{}", super::Channel::BUILT.as_str())
        );
        let scripts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/release");
        for script in ["build-desktop.sh", "verify-release.py"] {
            let text = std::fs::read_to_string(scripts.join(script)).unwrap();
            assert!(text.contains("batonly-update-channel:"), "{script}");
        }
    }

    /// The fixture was made by `scripts/release/updater.py` (minisign, the
    /// version in the trusted comment), the way release packages are
    /// signed; this checks the plugin accepts that format.
    #[test]
    fn the_plugin_accepts_packages_signed_by_the_release_script() {
        let app = app();
        let updater = app
            .handle()
            .updater_builder()
            .target("linux-x86_64")
            .build()
            .unwrap();
        let sig = std::fs::read_to_string(fixture("payload.bin.sig")).unwrap();
        let payload = std::fs::read(fixture("payload.bin")).unwrap();

        let update = updater
            .restore_update(manifest("1.2.3", sig.trim()))
            .unwrap()
            .expect("1.2.3 is newer than 0.1.0");
        update.verify(&payload).unwrap();

        // Tampered bytes fail.
        let mut bad = payload.clone();
        bad[0] ^= 1;
        assert!(update.verify(&bad).is_err());

        // The same signed package announced as another version fails: the
        // version is bound by the signature.
        let lying = updater
            .restore_update(manifest("9.9.9", sig.trim()))
            .unwrap()
            .unwrap();
        assert!(lying.verify(&payload).is_err());

        // Nothing older or equal is offered.
        assert!(
            updater
                .restore_update(manifest("0.1.0", sig.trim()))
                .unwrap()
                .is_none()
        );
    }

    /// The fixtures' signing time (`timestamp:` in `payload.bin.sig`).
    const SIGNED: u64 = 1_794_587_655;

    /// The fixture's stable comment with `timestamp:` changed to `fields`,
    /// signed (the comment only) by [`other_key`].
    fn other_at(fields: &str) -> String {
        let text = sig_text(&fixture_sig("payload.bin.sig"));
        let from = format!("timestamp:{SIGNED}\t");
        assert!(text.contains(&from));
        by_other(&text.replace(&from, fields))
    }

    /// An update offering 1.2.3 from the releases repository with
    /// signature `sig`, read by the fixture app.
    fn update_signed(sig: &str) -> tauri_plugin_updater::Update {
        let app = app();
        let package = format!("{}v1.2.3/Batonly.AppImage", super::PACKAGE_PREFIX);
        let manifest = serde_json::json!({
            "version": "1.2.3",
            "platforms": { "linux-x86_64": { "url": package, "signature": sig } }
        });
        linux_updater(&app)
            .restore_update(manifest)
            .unwrap()
            .unwrap()
    }

    /// `trust` with `newest_seen` and `retired` as given.
    fn seen(
        keys: &'static super::ReleaseKeys,
        newest_seen: Option<u64>,
        retired: Vec<super::KeyId>,
        now: u64,
    ) -> &'static super::Trust<'static> {
        let mut trust = super::Trust::fresh(keys, now);
        trust.newest_seen = newest_seen;
        trust.built_at = now;
        trust.retired = retired;
        Box::leak(Box::new(trust))
    }

    /// The current key signs: the update is taken, signed by it, and no
    /// key change is proved. The next (standby) key signs: the update is
    /// taken too, end to end, with the plugin given the standby key at run
    /// time (the current key's updater alone refuses the package), and the
    /// check proves the key change.
    #[test]
    fn the_current_and_the_next_key_are_accepted() {
        use super::{Channel, installable};
        let stable = fixture_sig("payload.bin.sig");
        let update = update_signed(&stable);

        let current = fresh(key_set(&[&fixture_key(), &other_key()]));
        let signed = installable(Channel::Stable, &update, super::PACKAGE_PREFIX, current).unwrap();
        assert_eq!(
            signed,
            super::Signed {
                signer: fixture_id(),
                time: SIGNED,
                beta: false
            }
        );
        assert_eq!(current.proven(), None);

        let keys = key_set(&[&other_key(), &fixture_key()]);
        let next = fresh(keys);
        let signed = installable(Channel::Stable, &update, super::PACKAGE_PREFIX, next).unwrap();
        assert_eq!(signed.signer, fixture_id());
        assert_eq!(
            next.proven(),
            Some(super::KeyChange {
                retired: other_id(),
                trusted: fixture_id()
            })
        );

        // End to end: fetched, verified by the app against the set and by
        // the plugin against the standby key.
        let s = Install::start();
        let app = app();
        assert_eq!(
            s.run_with(&app, keys, &[github(&s.repo.url("/good"))]),
            Ok(("1.2.3".to_owned(), s.payload.clone()))
        );
        // The plugin verifies against one key: the current key's updater
        // refuses the standby key's package, the rebound one takes it.
        let updaters = linux_updaters(&app, keys);
        let manifest = update.raw_json.clone();
        let read = updaters
            .reader()
            .unwrap()
            .restore_update(manifest)
            .unwrap()
            .unwrap();
        assert!(read.verify(&s.payload).is_err());
        let bound = super::rebind(&updaters, &read, fixture_id()).unwrap();
        bound.verify(&s.payload).unwrap();
        super::verify_package(&bound, &s.payload, next).unwrap();
    }

    /// A key this build doesn't embed is refused before the download, with
    /// its own code and the manual-install advice, and the message names
    /// only the key ID, never key material.
    #[test]
    fn an_unknown_key_is_refused() {
        use super::{Channel, installable};
        let trust = fresh(key_set(&[&other_key()]));
        let update = update_signed(&fixture_sig("payload.bin.sig"));
        let refused =
            installable(Channel::Stable, &update, super::PACKAGE_PREFIX, trust).unwrap_err();
        assert_eq!(
            refused,
            super::UpdateError::KeyUnknown {
                key_id: fixture_id().to_string()
            }
        );
        assert_eq!(refused.code(), Some("update_key_unknown"));
        let text = refused.to_string();
        assert!(text.contains(super::DOWNLOAD_URL), "{text}");
        let fixture_file = std::fs::read_to_string(fixture("test-key.pub")).unwrap();
        let key_line = fixture_file.lines().nth(1).unwrap();
        assert!(!text.contains(key_line), "no key material: {text}");
        assert!(!text.contains(&fixture_key()), "no key material: {text}");

        // After the download too: the app's own verification of the
        // package refuses it under the same rule.
        let payload = std::fs::read(fixture("payload.bin")).unwrap();
        let refused = super::verify_package(&update, &payload, trust).unwrap_err();
        assert_eq!(refused.code(), Some("update_key_unknown"));
    }

    /// A key this computer has seen retired is refused before anything is
    /// verified (a signature that doesn't verify at all is refused the same
    /// way), and after the download.
    #[test]
    fn a_retired_key_is_refused() {
        use super::{Channel, installable};
        let keys = key_set(&[&fixture_key(), &other_key()]);
        let trust = seen(keys, None, vec![fixture_id()], NOW);
        let stable = fixture_sig("payload.bin.sig");
        let retired = super::UpdateError::KeyRetired {
            key_id: fixture_id().to_string(),
        };
        let update = update_signed(&stable);
        assert_eq!(
            installable(Channel::Stable, &update, super::PACKAGE_PREFIX, trust),
            Err(retired.clone())
        );
        assert_eq!(retired.code(), Some("update_key_retired"));
        // A broken global signature under the retired key: still "retired".
        let text = sig_text(&stable);
        let global = text.lines().nth(3).unwrap();
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(global)
            .unwrap();
        bytes[0] ^= 1;
        let broken = sig_b64(&text.replace(
            global,
            &base64::engine::general_purpose::STANDARD.encode(bytes),
        ));
        assert_eq!(
            installable(
                Channel::Stable,
                &update_signed(&broken),
                super::PACKAGE_PREFIX,
                trust
            ),
            Err(retired.clone())
        );
        let payload = std::fs::read(fixture("payload.bin")).unwrap();
        assert_eq!(
            super::verify_package(&update, &payload, trust),
            Err(retired)
        );
        // The standby key isn't retired: a change it proved is not proved
        // again once the current key is on the list.
        assert_eq!(trust.proven(), None);
    }

    /// The signing time (SC-07): one signed before the newest seen on the
    /// channel is refused (a replayed older update), whatever its version;
    /// the same time is fine; up to a day ahead of the clock is fine, more
    /// is refused; and a comment with no time, two, or a malformed one is
    /// refused.
    #[test]
    fn an_older_signing_time_is_refused() {
        use super::{Channel, installable};
        let keys = key_set(&[&other_key()]);
        let update = update_signed(&other_at(&format!("timestamp:{SIGNED}\t")));
        let at = |newest: Option<u64>, now: u64| {
            installable(
                Channel::Stable,
                &update,
                super::PACKAGE_PREFIX,
                seen(keys, newest, Vec::new(), now),
            )
        };
        assert_eq!(at(None, NOW).map(|s| s.time), Ok(SIGNED));
        assert_eq!(at(Some(SIGNED), NOW).map(|s| s.time), Ok(SIGNED));
        assert_eq!(at(Some(SIGNED - 1), NOW).map(|s| s.time), Ok(SIGNED));
        let replay = at(Some(SIGNED + 1), NOW).unwrap_err();
        assert_eq!(
            replay,
            super::UpdateError::SignedBeforeSeen {
                signed_at: SIGNED,
                newest: SIGNED + 1
            }
        );
        assert_eq!(replay.code(), Some("update_signed_before_seen"));
        assert!(replay.to_string().contains("ignored"), "{replay}");
        // A day ahead of the clock is fine; a second more is not.
        let day = 86_400;
        assert!(at(None, SIGNED - day).is_ok());
        let ahead = at(None, SIGNED - day - 1).unwrap_err();
        assert_eq!(
            ahead,
            super::UpdateError::SignedInFuture {
                signed_at: SIGNED,
                now: SIGNED - day - 1
            }
        );
        assert_eq!(ahead.code(), Some("update_signed_in_future"));

        for fields in [
            "",
            "timestamp:\t",
            "timestamp:0\t",
            &format!("timestamp:0{SIGNED}\t"),
            &format!("timestamp:{SIGNED}.0\t"),
            "timestamp:1\t",
            &format!("timestamp:{SIGNED}\ttimestamp:{SIGNED}\t"),
            &format!("Timestamp:{SIGNED}\t"),
        ] {
            let refused = installable(
                Channel::Stable,
                &update_signed(&other_at(fields)),
                super::PACKAGE_PREFIX,
                fresh(keys),
            )
            .unwrap_err();
            assert_eq!(refused.code(), None, "{fields:?}");
            assert!(
                refused.to_string().contains("signing time"),
                "{fields:?}: {refused}"
            );
        }

        // End to end: a replayed older release isn't fetched at all.
        let s = Install::start();
        let app = app();
        let fixture_keys = key_set(&[&fixture_key()]);
        let (updaters, client) = (linux_updaters(&app, fixture_keys), feed_client());
        let packages = s.files.url("/");
        let endpoints = [github(&s.repo.url("/good"))];
        let trust = seen(fixture_keys, Some(SIGNED + 60), Vec::new(), NOW);
        let look = lookup(&updaters, &client, &endpoints, &packages, trust);
        let refused = tauri::async_runtime::block_on(super::fetch_verified(
            &look,
            &super::fetch::testing::package_client(),
        ))
        .err()
        .expect("refused");
        assert_eq!(refused.code(), Some("update_signed_before_seen"));
        assert_eq!(s.files.heads().len(), 0, "nothing downloaded");
    }

    /// What a check proves is written to `update-seen.json` and read back
    /// by the next check: the signing time (so an older update is then
    /// refused) and a key change (so the retired key is then refused),
    /// under the command line's channel rule (a stable-signed update on a
    /// beta build is recorded on both channels).
    #[test]
    fn the_floor_is_persisted() {
        use super::{Channel, Trust, installable, remember};
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        let keys = key_set(&[&other_key(), &fixture_key()]);

        let first = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        assert_eq!(
            (first.newest_seen, first.retired.clone()),
            (None, Vec::new())
        );
        let update = update_signed(&fixture_sig("payload.bin.sig"));
        let signed = installable(Channel::Stable, &update, super::PACKAGE_PREFIX, &first).unwrap();
        remember(&dir, &first, Channel::Stable, Some(signed));

        let next = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        assert_eq!(next.newest_seen, Some(SIGNED));
        assert_eq!(next.retired, vec![other_id()]);
        // The current key is retired now: refused.
        let by_current = update_signed(&other_at(&format!("timestamp:{}\t", SIGNED + 10)));
        assert_eq!(
            installable(Channel::Stable, &by_current, super::PACKAGE_PREFIX, &next)
                .map_err(|e| e.code()),
            Err(Some("update_key_retired"))
        );
        // The same update checked again is fine.
        assert!(installable(Channel::Stable, &update, super::PACKAGE_PREFIX, &next).is_ok());

        // The signing time survives a restart: an older update is refused.
        // (Signed by `other`, whose comments these tests can sign.)
        let times = DataDir::new(tmp.path().join("times"));
        let other = key_set(&[&other_key()]);
        let t = Trust::load(other, &times, Channel::Stable, NOW).unwrap();
        let newer = update_signed(&other_at(&format!("timestamp:{}\t", SIGNED + 10)));
        let signed = installable(Channel::Stable, &newer, super::PACKAGE_PREFIX, &t).unwrap();
        remember(&times, &t, Channel::Stable, Some(signed));
        let restarted = Trust::load(other, &times, Channel::Stable, NOW).unwrap();
        assert_eq!(restarted.newest_seen, Some(SIGNED + 10));
        let replay = update_signed(&other_at(&format!("timestamp:{SIGNED}\t")));
        assert_eq!(
            installable(Channel::Stable, &replay, super::PACKAGE_PREFIX, &restarted)
                .map_err(|e| e.code()),
            Err(Some("update_signed_before_seen"))
        );
        // Each channel against its own record: nothing seen on beta yet.
        let on_beta = Trust::load(other, &times, Channel::Beta, NOW).unwrap();
        assert_eq!(on_beta.newest_seen, None);

        // On a beta build, a stable-signed update is recorded on both.
        let beta_dir = DataDir::new(tmp.path().join("beta"));
        let beta = Trust::load(keys, &beta_dir, Channel::Beta, NOW).unwrap();
        let signed = installable(Channel::Beta, &update, super::PACKAGE_PREFIX, &beta).unwrap();
        remember(&beta_dir, &beta, Channel::Beta, Some(signed));
        let (record, _) = beta_dir.load_update_record(super::timestamp(NOW)).unwrap();
        assert_eq!(record.times.get("beta"), Some(&SIGNED));
        assert_eq!(record.times.get("stable"), Some(&SIGNED));
        // And a beta-signed one only on `beta`.
        let only_beta = DataDir::new(tmp.path().join("only-beta"));
        let t = Trust::load(keys, &only_beta, Channel::Beta, NOW).unwrap();
        let beta_update = update_signed(&fixture_sig("payload-beta.bin.sig"));
        let signed = installable(Channel::Beta, &beta_update, super::PACKAGE_PREFIX, &t).unwrap();
        assert!(signed.beta);
        remember(&only_beta, &t, Channel::Beta, Some(signed));
        let (record, _) = only_beta.load_update_record(super::timestamp(NOW)).unwrap();
        assert_eq!(record.times.get("beta"), Some(&SIGNED));
        assert_eq!(record.times.get("stable"), None);
    }

    /// A damaged `update-seen.json` is set aside (kept next to it as
    /// `update-seen.json.corrupt-<ms>`) and the record starts again: the
    /// check goes on with nothing seen, and its result is recorded in a
    /// new file. A time more than a day past the clock is not damage: the
    /// check fails closed, and the file is left as it is.
    #[test]
    fn a_damaged_record_is_set_aside_and_one_ahead_of_the_clock_fails_closed() {
        use super::{Channel, Trust, installable, remember};
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        let keys = key_set(&[&fixture_key()]);
        // Made by the record's own writer first (owner-only folder and
        // file), then overwritten.
        dir.record_update_seen("stable", SIGNED, super::timestamp(NOW))
            .unwrap();
        let file = tmp.path().join("data/update-seen.json");
        for (i, damage) in [
            &b"not json"[..],
            b"[]",
            b"{\"stable\": \"soon\"}",
            b"{\"nightly\": 1}",
            b"{\"retired_keys\": [\"not a key id\"]}",
            b"\xff\xfe",
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(&file, damage).unwrap();
            // A clock a second on each time, so each is set aside under a
            // name of its own.
            let now = NOW + u64::try_from(i).unwrap();
            let trust = Trust::load(keys, &dir, Channel::Stable, now).unwrap();
            assert_eq!(trust.newest_seen, None, "{damage:?}");
            assert!(trust.retired.is_empty(), "{damage:?}");
            assert!(!file.exists(), "set aside: {damage:?}");
            let update = update_signed(&fixture_sig("payload.bin.sig"));
            let signed =
                installable(Channel::Stable, &update, super::PACKAGE_PREFIX, &trust).unwrap();
            remember(&dir, &trust, Channel::Stable, Some(signed));
            let again = Trust::load(keys, &dir, Channel::Stable, now).unwrap();
            assert_eq!(again.newest_seen, Some(SIGNED), "{damage:?}");
        }
        let aside = std::fs::read_dir(tmp.path().join("data"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("update-seen.json.corrupt-")
            })
            .count();
        assert_eq!(aside, 6, "the damaged files are kept");

        let ahead = format!("{{\"stable\": {}}}", NOW + 3 * 86_400);
        std::fs::write(&file, &ahead).unwrap();
        let refused = Trust::load(keys, &dir, Channel::Stable, NOW)
            .err()
            .expect("fails closed");
        assert!(refused.to_string().contains("clock"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            ahead,
            "left as it is"
        );
    }

    /// Review F1: once a verified standby signature proves the key change,
    /// the current key is retired for the rest of the same run. The project's
    /// host offers a standby-signed update this build may not install (it is
    /// announced as another version than it is signed for), which is passed
    /// over; the releases repository then offers a genuine current-key
    /// update. That one is refused as retired, not taken, and the check
    /// records the retired key but no signing time.
    #[test]
    fn a_key_change_proved_in_a_check_retires_the_key_for_the_rest_of_it() {
        // `fixture` is the current key, `other` the standby.
        let keys = key_set(&[&fixture_key(), &other_key()]);
        let app = app();
        let current = fixture_sig("payload.bin.sig");
        let by_standby = by_other(&sig_text(&current));
        let package = format!("{}v1.2.3/Batonly.AppImage", super::PACKAGE_PREFIX);
        let linux = "linux-x86_64";
        let host = Server::start([("/standby", offer("999.0.0", linux, &package, &by_standby))]);
        let repo = Server::start([("/current", offer("1.2.3", linux, &package, &current))]);
        let endpoints = [
            feed_host(&host.url("/standby")),
            github(&repo.url("/current")),
        ];
        let (updaters, client) = (linux_updaters(&app, keys), feed_client());
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        let trust = super::Trust::load(keys, &dir, super::Channel::Stable, NOW).unwrap();
        let look = lookup(
            &updaters,
            &client,
            &endpoints,
            super::PACKAGE_PREFIX,
            &trust,
        );
        let found = tauri::async_runtime::block_on(super::newer_from(&look));
        let refused = found.as_ref().err().expect("refused");
        assert_eq!(
            refused,
            &super::UpdateError::KeyRetired {
                key_id: fixture_id().to_string()
            }
        );
        assert_eq!(asked(&host, "/standby"), 1);
        assert_eq!(asked(&repo, "/current"), 1);
        // What `check` records: the retired key, and no signing time.
        let signed = found
            .as_ref()
            .ok()
            .and_then(|f| f.as_ref().map(|f| f.signed));
        super::remember(&dir, &trust, super::Channel::Stable, signed);
        let (record, _) = dir.load_update_record(super::timestamp(NOW)).unwrap();
        assert_eq!(record.retired_keys, vec![fixture_id().to_string()]);
        assert!(record.times.is_empty(), "{:?}", record.times);
    }

    /// The same on the install path: the project's host's standby-signed
    /// update passes every check before the download, so the key change is
    /// proved, but its package doesn't verify; the releases repository's
    /// current-key update asked on the retry is then refused as retired,
    /// before its package is fetched, and so would its package be after.
    #[test]
    fn after_a_proved_key_change_the_install_retry_refuses_the_old_key() {
        let keys = key_set(&[&fixture_key(), &other_key()]);
        let app = app();
        let payload = std::fs::read(fixture("payload.bin")).unwrap();
        let files = Server::start([("/v1.2.3/p.AppImage", Reply::Sized(payload.clone()))]);
        let at = files.url("/v1.2.3/p.AppImage");
        let current = fixture_sig("payload.bin.sig");
        // Its comment signed by the standby; the package signature is still
        // the current key's, so the package fails the app's verification.
        let by_standby = by_other(&sig_text(&current));
        let linux = "linux-x86_64";
        let host = Server::start([("/standby", offer("1.2.3", linux, &at, &by_standby))]);
        let repo = Server::start([("/current", offer("1.2.3", linux, &at, &current))]);
        let endpoints = [
            feed_host(&host.url("/standby")),
            github(&repo.url("/current")),
        ];
        let (updaters, client) = (linux_updaters(&app, keys), feed_client());
        let trust = fresh(keys);
        let packages = files.url("/");
        let look = lookup(&updaters, &client, &endpoints, &packages, trust);
        let refused = tauri::async_runtime::block_on(super::fetch_verified(
            &look,
            &super::fetch::testing::package_client(),
        ))
        .err()
        .expect("refused");
        assert_eq!(refused.code(), Some("update_key_retired"), "{refused}");
        assert_eq!(asked(&repo, "/current"), 1);
        assert_eq!(files.heads().len(), 1, "only the host's package");
        // And the package itself, after a download, under the same state.
        let update = update_signed(&current);
        assert_eq!(
            super::verify_package(&update, &payload, trust).map_err(|e| e.code()),
            Err(Some("update_key_retired"))
        );
    }

    /// #878 (review F3): `retired_now` is honoured on the probe path. Keys:
    /// `other` is current, `fixture` the standby. The project's host serves
    /// a standby-signed manifest announced as another version than it is
    /// signed for: refused, but it proves the key change. The releases
    /// repository then serves a genuine current-key manifest for this
    /// version (nothing newer: the probe reads it), which must be refused
    /// as retired, not taken as "up to date". Mutation: `installable` using
    /// the start-of-check list for a manifest that offers nothing newer
    /// fails this test.
    #[test]
    fn a_key_change_proved_earlier_in_a_check_retires_the_key_on_the_probe_path() {
        let keys = key_set(&[&other_key(), &fixture_key()]);
        let package = repo_package();
        let linux = "linux-x86_64";
        let standby = fixture_sig("payload.bin.sig");
        let host = Server::start([("/standby", offer("999.0.0", linux, &package, &standby))]);
        let repo = Server::start([(
            "/current",
            offer("0.1.0", linux, &package, &other_for("0.1.0", SIGNED)),
        )]);
        let endpoints = [
            feed_host(&host.url("/standby")),
            github(&repo.url("/current")),
        ];
        let trust = super::Trust::fresh(keys, NOW);
        // Alone, the repository's manifest is a genuine "up to date".
        assert_eq!(
            current_time(looked(keys, &trust, &[github(&repo.url("/current"))])),
            Ok(SIGNED)
        );
        let refused = looked(keys, &trust, &endpoints).err().expect("refused");
        assert_eq!(
            refused,
            super::UpdateError::KeyRetired {
                key_id: other_id().to_string()
            }
        );
        assert_eq!(asked(&host, "/standby"), 1);
        assert_eq!(asked(&repo, "/current"), 2, "once alone, once after");
    }

    /// The fixture's stable comment, announced as `version` and signed at
    /// `time` by [`other_key`].
    fn other_for(version: &str, time: u64) -> String {
        let text = sig_text(&fixture_sig("payload.bin.sig"));
        let from = format!("timestamp:{SIGNED}\t");
        assert!(text.contains(&from) && text.contains("\tversion:1.2.3\n"));
        by_other(
            &text
                .replace(&from, &format!("timestamp:{time}\t"))
                .replace("\tversion:1.2.3\n", &format!("\tversion:{version}\n")),
        )
    }

    /// The releases repository's package URL for the fixture manifests.
    fn repo_package() -> String {
        format!("{}v1.2.3/Batonly.AppImage", super::PACKAGE_PREFIX)
    }

    /// What `look_for` finds on `endpoints`, for a stable build under
    /// `trust`, with the keys `keys`.
    fn looked(
        keys: &'static super::ReleaseKeys,
        trust: &super::Trust<'_>,
        endpoints: &[super::Endpoint],
    ) -> Result<super::Checked, super::UpdateError> {
        let app = app();
        let (updaters, client) = (linux_updaters(&app, keys), feed_client());
        let look = lookup(&updaters, &client, endpoints, super::PACKAGE_PREFIX, trust);
        tauri::async_runtime::block_on(super::look_for(&look))
    }

    /// The signing time `looked` took for a manifest that offers nothing
    /// newer, or why it was refused.
    fn current_time(
        found: Result<super::Checked, super::UpdateError>,
    ) -> Result<u64, super::UpdateError> {
        match found? {
            super::Checked::Current(signed) => Ok(signed.time),
            super::Checked::Nothing => panic!("nothing was checked"),
            super::Checked::Newer(_) => panic!("offered something newer"),
        }
    }

    /// #855: the plugin returns no update, and so no signature, for a
    /// manifest that offers nothing newer. The probe reads it anyway, and
    /// it is checked as a newer one is: a genuine current manifest is taken
    /// as "up to date" with its signing time; one an honest mirror could
    /// not serve is refused, whatever its version: a replayed older
    /// manifest (a hostile mirror freezing the app on its version), a time
    /// in the future, a retired or unknown key, an edited comment, a
    /// package from outside the releases repository.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_manifest_that_offers_nothing_newer_is_checked_like_a_newer_one() {
        let keys = key_set(&[&other_key()]);
        let package = repo_package();
        let linux = "linux-x86_64";
        let genuine = other_for("0.1.0", SIGNED);
        // The plugin's own reader has nothing to say about these.
        let app = app();
        for version in ["0.1.0", "0.0.9"] {
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&manifest_bytes(&package, None)).unwrap();
            manifest["version"] = serde_json::json!(version);
            assert!(
                linux_updater(&app)
                    .restore_update(manifest)
                    .unwrap()
                    .is_none(),
                "{version} is not newer than 0.1.0: the plugin offers nothing, and no signature"
            );
        }

        let server = Server::start([
            ("/current", offer("0.1.0", linux, &package, &genuine)),
            // An old release's genuine manifest, signed a week before the
            // newest one this computer has seen, served again.
            (
                "/replay",
                offer(
                    "0.0.9",
                    linux,
                    &package,
                    &other_for("0.0.9", SIGNED - 7 * 86_400),
                ),
            ),
            // The current version's, signed before what was seen.
            (
                "/replay-same",
                offer("0.1.0", linux, &package, &other_for("0.1.0", SIGNED - 1)),
            ),
            (
                "/future",
                offer(
                    "0.1.0",
                    linux,
                    &package,
                    &other_for("0.1.0", NOW + 2 * 86_400),
                ),
            ),
            (
                "/outside",
                offer(
                    "0.1.0",
                    linux,
                    "https://example.invalid/p.AppImage",
                    &genuine,
                ),
            ),
            (
                "/edited",
                offer(
                    "0.1.0",
                    linux,
                    &package,
                    &sig_b64(&sig_text(&genuine).replace(
                        &format!("timestamp:{SIGNED}\t"),
                        &format!("timestamp:{}\t", SIGNED + 1_000),
                    )),
                ),
            ),
            (
                "/named-newer",
                offer("0.1.0", linux, &package, &other_for("0.2.0", SIGNED)),
            ),
            (
                "/other-platform",
                offer("0.1.0", "windows-x86_64", &package, &genuine),
            ),
            ("/none", Reply::Status(204)),
        ]);
        let at = |path: &str| vec![github(&server.url(path))];
        let seen_at =
            |newest: Option<u64>, retired: Vec<super::KeyId>| seen(keys, newest, retired, NOW);

        // Genuine, signed at the newest seen or before anything was seen.
        for newest in [None, Some(SIGNED), Some(SIGNED - 5)] {
            assert_eq!(
                current_time(looked(keys, seen_at(newest, vec![]), &at("/current"))),
                Ok(SIGNED),
                "{newest:?}"
            );
        }

        let refused = |path: &str, trust: &super::Trust<'_>| {
            looked(keys, trust, &at(path))
                .err()
                .unwrap_or_else(|| panic!("{path} was taken"))
        };
        let trust = seen_at(Some(SIGNED), vec![]);
        assert_eq!(
            refused("/replay", trust),
            super::UpdateError::SignedBeforeSeen {
                signed_at: SIGNED - 7 * 86_400,
                newest: SIGNED
            }
        );
        assert_eq!(
            refused("/replay-same", trust),
            super::UpdateError::SignedBeforeSeen {
                signed_at: SIGNED - 1,
                newest: SIGNED
            }
        );
        assert_eq!(
            refused("/future", trust).code(),
            Some("update_signed_in_future")
        );
        // These four have codes, so the window can say so (#878).
        for (path, code, text, what) in [
            (
                "/outside",
                "update_outside_repository",
                "outside",
                "package outside the releases repository",
            ),
            (
                "/edited",
                "update_signature_invalid",
                "isn't the release key's",
                "edited comment",
            ),
            (
                "/named-newer",
                "update_version_mismatch",
                "signed as",
                "announced one version, signed as another",
            ),
            (
                "/other-platform",
                "update_no_platform_entry",
                "was not found in the response",
                "no entry for this platform",
            ),
        ] {
            let e = refused(path, trust);
            assert_eq!(e.code(), Some(code), "{what}");
            assert!(e.to_string().contains(text), "{what}: {e}");
        }
        // The key rules.
        assert_eq!(
            refused("/current", seen_at(None, vec![other_id()])),
            super::UpdateError::KeyRetired {
                key_id: other_id().to_string()
            }
        );
        let unknown = key_set(&[&fixture_key()]);
        assert_eq!(
            looked(unknown, seen(unknown, None, vec![], NOW), &at("/current"))
                .err()
                .map(|e| e.code()),
            Some(Some("update_key_unknown"))
        );
        // No manifest yet: nothing to check.
        assert!(matches!(
            looked(keys, trust, &at("/none")),
            Ok(super::Checked::Nothing)
        ));
    }

    /// A hostile mirror in front of the releases repository, as the app
    /// asks them: the project's host serves an old manifest (nothing newer,
    /// as the plugin sees it). It is passed over for the repository, whose
    /// genuine manifest is the check's answer; and if the repository is
    /// the one that replays, that is refused. Neither is taken as "up to
    /// date".
    #[test]
    fn a_mirror_replaying_an_old_manifest_cannot_freeze_the_app_silently() {
        let keys = key_set(&[&other_key()]);
        let package = repo_package();
        let linux = "linux-x86_64";
        let old = other_for("0.0.9", SIGNED - 86_400);
        let host = Server::start([("/old", offer("0.0.9", linux, &package, &old))]);
        let repo = Server::start([
            (
                "/current",
                offer("0.1.0", linux, &package, &other_for("0.1.0", SIGNED)),
            ),
            ("/old", offer("0.0.9", linux, &package, &old)),
        ]);
        let trust = seen(keys, Some(SIGNED), vec![], NOW);
        let endpoints = [feed_host(&host.url("/old")), github(&repo.url("/current"))];
        assert_eq!(
            current_time(looked(keys, trust, &endpoints)),
            Ok(SIGNED),
            "the repository's genuine manifest decides"
        );
        // The repository itself serves the replay: refused.
        let endpoints = [feed_host(&host.url("/old")), github(&repo.url("/old"))];
        let refused = looked(keys, trust, &endpoints).err().expect("refused");
        assert_eq!(refused.code(), Some("update_signed_before_seen"));
        // As the only endpoint, too.
        let endpoints = [feed_host(&host.url("/old"))];
        assert_eq!(
            looked(keys, trust, &endpoints).err().map(|e| e.code()),
            Some(Some("update_signed_before_seen"))
        );
    }

    /// What a manifest that offers nothing newer proves is recorded as the
    /// command line records it for "up to date": its signing time, and a
    /// key change a standby signature proves. A replay of an older manifest
    /// is refused after a restart.
    #[test]
    fn a_current_manifest_s_time_and_key_change_are_recorded() {
        use super::{Channel, Trust, remember};
        let package = repo_package();
        let linux = "linux-x86_64";
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        // `fixture` is the current key, `other` the standby.
        let keys = key_set(&[&fixture_key(), &other_key()]);
        let server = Server::start([
            (
                "/standby",
                offer("0.1.0", linux, &package, &other_for("0.1.0", SIGNED)),
            ),
            (
                "/old",
                offer("0.0.9", linux, &package, &other_for("0.0.9", SIGNED - 60)),
            ),
        ]);
        let trust = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        let found = looked(keys, &trust, &[github(&server.url("/standby"))]).unwrap();
        let super::Checked::Current(signed) = found else {
            panic!("nothing newer");
        };
        let notice = remember(&dir, &trust, Channel::Stable, Some(signed));
        assert_eq!(
            notice,
            Some(super::Notice::KeyChanged {
                retired: fixture_id().to_string(),
                trusted: other_id().to_string(),
            })
        );
        let (record, _) = dir.load_update_record(super::timestamp(NOW)).unwrap();
        assert_eq!(record.times.get("stable"), Some(&SIGNED));
        assert_eq!(record.retired_keys, vec![fixture_id().to_string()]);

        // Restart: the older manifest is refused.
        let restarted = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        assert_eq!(restarted.newest_seen, Some(SIGNED));
        let refused = looked(keys, &restarted, &[github(&server.url("/old"))])
            .err()
            .expect("refused");
        assert_eq!(refused.code(), Some("update_signed_before_seen"));
    }

    /// #856: a damaged record and a recorded key change are kept as notices
    /// for the window (key IDs only), once each; a refusal is kept as the
    /// last check's, and cleared by a check that isn't refused.
    #[test]
    fn the_status_keeps_notices_and_the_last_refusal() {
        use super::{Channel, Checked, Notice, Status, Trust};
        let keys = key_set(&[&other_key()]);
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        dir.record_update_seen("stable", SIGNED, super::timestamp(NOW))
            .unwrap();
        let file = tmp.path().join("data/update-seen.json");

        let healthy = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        assert!(!healthy.damaged);
        let mut status = Status::default();
        status.noted(&healthy, None);
        assert_eq!(status.notices.len(), 0);

        std::fs::write(&file, b"not json").unwrap();
        let damaged = Trust::load(keys, &dir, Channel::Stable, NOW).unwrap();
        assert!(damaged.damaged, "set aside");
        status.noted(&damaged, None);
        status.noted(&damaged, None);
        assert_eq!(status.notices, vec![Notice::RecordDamaged]);
        assert_eq!(Notice::RecordDamaged.code(), "update_record_damaged");

        let changed = Notice::KeyChanged {
            retired: fixture_id().to_string(),
            trusted: other_id().to_string(),
        };
        assert_eq!(changed.code(), "update_key_changed");
        status.noted(&healthy, Some(changed.clone()));
        assert_eq!(status.notices, vec![Notice::RecordDamaged, changed]);

        // Nothing newer, checked: up to date, since the newest signing time.
        let trust = seen(keys, Some(SIGNED), vec![], NOW);
        let signed = super::Signed {
            signer: other_id(),
            time: SIGNED + 5,
            beta: false,
        };
        status.after_check(trust, &Ok(Checked::Current(signed)));
        assert!(status.up_to_date);
        assert_eq!(status.newest_signed_at, Some(SIGNED + 5));
        assert_eq!(status.refused, None);
        // A bare 204 has no signature: it never says "up to date" (#878).
        status.after_check(trust, &Ok(Checked::Nothing));
        assert!(!status.up_to_date);
        assert_eq!(status.newest_signed_at, Some(SIGNED));

        // Refused: not up to date, and why. A failure without a code (the
        // network) is not a finding, and does not hide one already shown.
        let replay = super::UpdateError::SignedBeforeSeen {
            signed_at: SIGNED - 1,
            newest: SIGNED,
        };
        status.after_check(trust, &Err(replay.clone()));
        assert!(!status.up_to_date);
        assert_eq!(status.refused, Some(replay.clone()));
        status.after_check(trust, &Err(super::UpdateError::Other("offline".into())));
        assert_eq!(status.refused, Some(replay.clone()), "kept");
        assert!(!status.up_to_date);
        // A bare 204 doesn't clear it either: nothing was verified.
        status.after_check(trust, &Ok(Checked::Nothing));
        assert_eq!(status.refused, Some(replay));
        // A newer coded refusal replaces it; a verified manifest clears it.
        let outside =
            super::UpdateError::refused(super::REFUSED_OUTSIDE, "the manifest points outside");
        status.after_check(trust, &Err(outside.clone()));
        assert_eq!(status.refused, Some(outside));
        let signed = super::Signed {
            signer: other_id(),
            time: SIGNED,
            beta: false,
        };
        status.after_check(trust, &Ok(Checked::Current(signed)));
        assert_eq!(status.refused, None);
        assert!(status.up_to_date);
    }

    /// #878 (review): the warnings follow the record after EVERY check that
    /// loaded it, failed ones included: a mirror that keeps the check
    /// failing (404, 5xx, garbage, timeout) can't hide them. Rule: the
    /// newest release seen signed over 90 days ago gives `Stale` (exactly 90
    /// days does not); with no release seen at all (fresh install, deleted
    /// or damaged record) a build over 90 days old gives `NeverVerified`
    /// (N = 90, from `BUILT_AT`; exactly 90 does not). Neither shows with a
    /// newer update on offer (not built here: `Found` needs a real update).
    #[test]
    fn the_warnings_follow_the_record_after_a_failed_check_too() {
        use super::{Notice, Status, UpdateError};
        let keys = key_set(&[&other_key()]);
        let day = 86_400;
        let failures = || {
            [
                Err(UpdateError::Other("offline".into())),
                Err(UpdateError::Other(super::NO_MANIFEST.into())),
                Err(UpdateError::refused(super::REFUSED_OUTSIDE, "outside")),
                Ok(super::Checked::Nothing),
            ]
        };
        for failed in failures() {
            // A record 91 days old warns; exactly 90 does not.
            let mut s = Status::default();
            s.after_check(seen(keys, Some(SIGNED), vec![], SIGNED + 91 * day), &failed);
            assert_eq!(s.notices, vec![Notice::Stale { signed_at: SIGNED }]);
            let mut s = Status::default();
            s.after_check(seen(keys, Some(SIGNED), vec![], SIGNED + 90 * day), &failed);
            assert_eq!(s.notices, vec![]);
            // No record: the build's date is the floor.
            let never = |built_at: u64, now: u64| {
                let mut trust = super::Trust::fresh(keys, now);
                trust.built_at = built_at;
                let mut s = Status::default();
                s.after_check(&trust, &failed);
                s.notices
            };
            assert_eq!(
                never(SIGNED, SIGNED + 91 * day),
                vec![Notice::NeverVerified { built_at: SIGNED }]
            );
            assert_eq!(never(SIGNED, SIGNED + 90 * day), vec![]);
        }
        assert_eq!(
            Notice::NeverVerified { built_at: 0 }.code(),
            "update_never_verified"
        );
        // A kept notice is replaced, never doubled, and a later healthy
        // record removes it.
        let mut s = Status::default();
        let old = seen(keys, Some(SIGNED), vec![], SIGNED + 91 * day);
        s.after_check(old, &Err(UpdateError::Other("offline".into())));
        s.after_check(old, &Err(UpdateError::Other("offline".into())));
        assert_eq!(s.notices.len(), 1);
        let lately = seen(keys, Some(SIGNED + 50 * day), vec![], SIGNED + 91 * day);
        s.after_check(lately, &Err(UpdateError::Other("offline".into())));
        assert_eq!(s.notices, vec![]);
        // The build floor is the compiled-in date, not zero or now.
        let built = std::hint::black_box(super::BUILT_AT);
        assert!(built > 1_700_000_000, "{built}");
    }

    /// #878 (review): a refusal that outlives later failed checks says when
    /// it was found; a verified check clears both.
    #[test]
    fn a_kept_refusal_is_dated_by_the_check_it_is_from() {
        use super::{Checked, Status, UpdateError};
        let keys = key_set(&[&other_key()]);
        let mut s = Status::default();
        let refusal = UpdateError::refused(super::REFUSED_VERSION, "mismatch");
        s.after_check(seen(keys, Some(SIGNED), vec![], NOW), &Err(refusal.clone()));
        assert_eq!(
            (s.refused.clone(), s.refused_at),
            (Some(refusal.clone()), Some(NOW))
        );
        s.after_check(
            seen(keys, Some(SIGNED), vec![], NOW + 3_600),
            &Err(UpdateError::Other("offline".into())),
        );
        assert_eq!(
            (s.refused.clone(), s.refused_at),
            (Some(refusal.clone()), Some(NOW))
        );
        s.after_check(
            seen(keys, Some(SIGNED), vec![], NOW + 7_200),
            &Ok(Checked::Nothing),
        );
        assert_eq!(s.refused_at, Some(NOW), "a bare 204 verifies nothing");
        let signed = super::Signed {
            signer: other_id(),
            time: SIGNED,
            beta: false,
        };
        s.after_check(
            seen(keys, Some(SIGNED), vec![], NOW + 7_200),
            &Ok(Checked::Current(signed)),
        );
        assert_eq!((s.refused, s.refused_at), (None, None));
    }

    /// #878: a check that found nothing newer warns when the newest release
    /// seen was signed more than 90 days ago (`batonly update`'s `stale`):
    /// not at exactly 90 days, yes a second later, also after a bare 204
    /// (which says nothing but what the record holds), and cleared by the
    /// next check that isn't stale. A refused or failed check leaves it as
    /// it was.
    #[test]
    fn the_status_warns_when_the_newest_release_seen_is_over_90_days_old() {
        use super::{Checked, Notice, Status};
        let keys = key_set(&[&other_key()]);
        let day = 86_400;
        let signed = |time| super::Signed {
            signer: other_id(),
            time,
            beta: false,
        };
        let stale = |status: &Status| {
            status
                .notices
                .iter()
                .any(|n| matches!(n, Notice::Stale { .. }))
        };
        // Exactly 90 days: not yet.
        let trust = seen(keys, Some(SIGNED), vec![], SIGNED + 90 * day);
        let mut status = Status::default();
        status.after_check(trust, &Ok(Checked::Current(signed(SIGNED))));
        assert!(!stale(&status));
        // A second later: warned, with the signing time, by both answers.
        let trust = seen(keys, Some(SIGNED), vec![], SIGNED + 90 * day + 1);
        status.after_check(trust, &Ok(Checked::Current(signed(SIGNED))));
        assert_eq!(status.notices, vec![Notice::Stale { signed_at: SIGNED }]);
        assert_eq!(Notice::Stale { signed_at: 0 }.code(), "update_stale");
        status.after_check(trust, &Ok(Checked::Nothing));
        assert_eq!(
            status.notices,
            vec![Notice::Stale { signed_at: SIGNED }],
            "one notice, not two; a 204 is judged by the record"
        );
        assert!(!status.up_to_date);
        // A failed or refused check leaves it.
        status.after_check(trust, &Err(super::UpdateError::Other("offline".into())));
        assert!(stale(&status));
        // Nothing seen at all: nothing to warn about.
        let mut fresh = Status::default();
        fresh.after_check(
            seen(keys, None, vec![], SIGNED + 400 * day),
            &Ok(Checked::Nothing),
        );
        assert!(!stale(&fresh));
        // A genuine newer manifest signed lately: no warning.
        status.after_check(trust, &Ok(Checked::Current(signed(SIGNED + 10 * day))));
        assert!(!stale(&status));
    }
}
