//! The sharing sign-in manager for one agent and friend.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::fs;

use batonly_sandbox::boxed::{BoxError, SignIn as X0SignIn, SignInContext, SignInState};
use serde::{Deserialize, Serialize};

use crate::folder::{SharingFolder, SharingSignInHome};
use crate::lock::{self, LockPurpose};
use crate::meta::{self, StoredState};
use crate::provider::{ProviderState, SignInProvider};
use crate::upstream::{SignInUpstream, UpstreamContext};
use crate::{SignInError, SignInStart, fs_util};

/// A clock for expiry and lease timestamps.
pub trait Clock: Send + Sync {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// The real system clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Timings for expiry, leases and lock waiting.
#[derive(Clone, Debug)]
pub struct BoxSignInConfig {
    /// Lifetime given to a new sign-in when the provider reports no expiry.
    pub default_expiry_ms: u64,
    /// How long a writer's lease record is valid.
    pub lease_ttl_ms: u64,
    /// How long a writer waits for another writer before giving up.
    pub lock_wait: Duration,
}

impl Default for BoxSignInConfig {
    fn default() -> Self {
        Self {
            default_expiry_ms: 60 * 60 * 1000,
            lease_ttl_ms: 60 * 1000,
            lock_wait: Duration::ZERO,
        }
    }
}

/// What a state report says, without any token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignInStatus {
    /// No sign-in is present.
    SignedOut,
    /// One-time sign-in is waiting for the owner inside the box.
    WaitingForUser {
        /// URL to open to finish sign-in.
        url: String,
    },
    /// Signed in and not yet expired.
    SignedIn {
        /// Account label, if known.
        account: Option<String>,
        /// Expiry timestamp in milliseconds since the Unix epoch.
        expires_at_ms: u64,
    },
    /// Signed in but past the stored expiry; a refresh is needed.
    Expired {
        /// Account label, if known.
        account: Option<String>,
        /// Expiry timestamp in milliseconds since the Unix epoch.
        expires_at_ms: u64,
    },
}

/// Safe state information for one sharing sign-in folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInReport {
    /// The agent name.
    pub agent: String,
    /// Provider profile id.
    pub profile: String,
    /// Friend id.
    pub friend_id: String,
    /// Current state.
    pub status: SignInStatus,
    /// Whether a refresh writer holds the lease now.
    pub refresh_in_progress: bool,
    /// When the last successful refresh happened, if recorded.
    pub last_refresh_at_ms: Option<u64>,
}

/// What a refresh attempt did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RefreshOutcome {
    /// The sign-in was still fresh; no writer ran.
    NotNeeded,
    /// This caller refreshed the sign-in.
    Refreshed {
        /// Account label, if known.
        account: Option<String>,
        /// New expiry timestamp.
        expires_at_ms: u64,
    },
    /// Another writer already held the lock; no refresh ran here.
    AlreadyRefreshing,
}

/// Sharing sign-in manager for one agent/friend folder.
pub struct BoxSignIn {
    folder: SharingFolder,
    provider: Arc<dyn SignInProvider>,
    upstream: Arc<dyn SignInUpstream>,
    clock: Arc<dyn Clock>,
    config: BoxSignInConfig,
}

impl BoxSignIn {
    /// Opens the sharing folder for one provider and friend and validates it
    /// is separate from the provider's real settings and sign-in paths.
    ///
    /// # Errors
    /// Returns [`SignInError::Invalid`] for a bad config or overlapping path,
    /// or [`SignInError::Io`] when the folder cannot be created.
    pub fn open(
        home: &SharingSignInHome,
        provider: Arc<dyn SignInProvider>,
        friend_id: &str,
        upstream: Arc<dyn SignInUpstream>,
        clock: Arc<dyn Clock>,
        config: BoxSignInConfig,
    ) -> Result<Self, SignInError> {
        if config.default_expiry_ms == 0 || config.lease_ttl_ms == 0 {
            return Err(SignInError::Invalid(
                "expiry and lease durations must be nonzero".into(),
            ));
        }
        let folder = home.folder(provider.as_ref(), friend_id)?;
        folder.ensure_dirs()?;
        meta::cleanup_temp_files(folder.control())?;
        Ok(Self {
            folder,
            provider,
            upstream,
            clock,
            config,
        })
    }

    /// The validated folder layout.
    #[must_use]
    pub fn folder(&self) -> &SharingFolder {
        &self.folder
    }

    /// Reports state without reading or returning a sign-in value.
    ///
    /// # Errors
    /// Returns [`SignInError`] when metadata or provider state cannot be read.
    pub fn report(&self) -> Result<SignInReport, SignInError> {
        let meta = meta::read_state(self.folder.control())?;
        let now = self.clock.now_ms();
        let status = self.status_from(&meta, now)?;
        let refresh_in_progress = meta::read_lease(self.folder.control())?
            .is_some_and(|lease| lease.purpose == "refresh" && lease.expires_at_ms > now);
        Ok(SignInReport {
            agent: self.folder.agent().to_owned(),
            profile: self.folder.profile().to_owned(),
            friend_id: self.folder.friend_id().to_owned(),
            status,
            refresh_in_progress,
            last_refresh_at_ms: meta.last_refresh_at_ms,
        })
    }

    fn status_from(&self, meta: &StoredState, now: u64) -> Result<SignInStatus, SignInError> {
        match self.provider.probe(self.folder.signin())? {
            ProviderState::SignedIn {
                account,
                expires_at_ms,
            } => {
                let account = account.or_else(|| meta.account.clone());
                let expires = if meta.signed_in {
                    meta.expires_at_ms.or(expires_at_ms)
                } else {
                    expires_at_ms
                }
                .unwrap_or_else(|| now.saturating_add(self.config.default_expiry_ms));
                if expires <= now {
                    Ok(SignInStatus::Expired {
                        account,
                        expires_at_ms: expires,
                    })
                } else {
                    Ok(SignInStatus::SignedIn {
                        account,
                        expires_at_ms: expires,
                    })
                }
            }
            ProviderState::SignedOut => {
                if let Some(url) = meta.waiting_url.clone() {
                    Ok(SignInStatus::WaitingForUser { url })
                } else {
                    Ok(SignInStatus::SignedOut)
                }
            }
        }
    }

    /// Starts the one-time interactive sign-in inside the box flow and
    /// records the waiting URL. Clears the sharing sign-in folder and scratch
    /// folders first so no old sign-in value stays behind, then keeps only the
    /// sharing-only sign-in folder for refresh and later friends. Verifies
    /// the provider marker's existence without reading or copying any token.
    ///
    /// # Errors
    /// Returns [`SignInError::Busy`] when another writer holds the lock, or
    /// the provider/upstream/box error.
    pub fn start_sign_in(&self) -> Result<SignInStart, SignInError> {
        self.folder.ensure_dirs()?;
        let now = self.clock.now_ms();
        let Some(_lock) = lock::acquire(
            &self.folder.lock_path(),
            self.folder.control(),
            LockPurpose::SignIn,
            now,
            self.config.lease_ttl_ms,
            self.config.lock_wait,
        )?
        else {
            return Err(SignInError::Busy);
        };
        self.clear_box_folders()?;
        meta::write_state(self.folder.control(), &StoredState::default())?;
        self.provider.prepare(self.folder.signin())?;
        let ctx = UpstreamContext {
            provider: self.provider.as_ref(),
            settings_home: self.folder.home(),
            signin_folder: self.folder.signin(),
            work: self.folder.work(),
            friend_id: self.folder.friend_id(),
        };
        let start = match self.upstream.start_sign_in(&ctx) {
            Ok(start) => start,
            Err(error) => {
                self.clear_box_folders()?;
                meta::write_state(self.folder.control(), &StoredState::default())?;
                return Err(error);
            }
        };
        // The scratch folders are not needed once the sign-in box ends; the
        // sharing-only sign-in folder stays for refresh and later friends.
        self.clear_scratch_folders()?;
        let mut meta = meta::read_state(self.folder.control())?;
        meta.waiting_url = Some(start.url.clone());
        meta::write_state(self.folder.control(), &meta)?;
        Ok(start)
    }

    fn clear_box_folders(&self) -> Result<(), SignInError> {
        fs_util::remove_tree(self.folder.home())?;
        fs_util::remove_tree(self.folder.signin())?;
        fs_util::remove_tree(self.folder.work())?;
        self.folder.ensure_dirs()?;
        Ok(())
    }

    fn clear_scratch_folders(&self) -> Result<(), SignInError> {
        fs_util::remove_tree(self.folder.home())?;
        fs_util::remove_tree(self.folder.work())?;
        self.folder.ensure_dirs()?;
        Ok(())
    }

    /// Refreshes the sign-in if it is expired, under the single-writer lock.
    ///
    /// # Errors
    /// Returns [`SignInError::NotSignedIn`] when the folder has no usable
    /// sign-in, or the provider/upstream/box error.
    pub fn refresh_if_needed(&self) -> Result<RefreshOutcome, SignInError> {
        self.refresh(false)
    }

    /// Refreshes the sign-in even if it is still fresh, under the same
    /// single-writer lock.
    ///
    /// # Errors
    /// Returns [`SignInError::NotSignedIn`] when the folder has no sign-in,
    /// or the provider/upstream/box error.
    pub fn force_refresh(&self) -> Result<RefreshOutcome, SignInError> {
        self.refresh(true)
    }

    fn refresh(&self, force: bool) -> Result<RefreshOutcome, SignInError> {
        let now = self.clock.now_ms();
        if !force {
            let meta = meta::read_state(self.folder.control())?;
            match self.status_from(&meta, now)? {
                SignInStatus::SignedIn { .. } => return Ok(RefreshOutcome::NotNeeded),
                SignInStatus::Expired { .. } => {}
                SignInStatus::SignedOut | SignInStatus::WaitingForUser { .. } => {
                    return Err(SignInError::NotSignedIn);
                }
            }
        }
        self.folder.ensure_dirs()?;
        let Some(_lock) = lock::acquire(
            &self.folder.lock_path(),
            self.folder.control(),
            LockPurpose::Refresh,
            now,
            self.config.lease_ttl_ms,
            self.config.lock_wait,
        )?
        else {
            return Ok(RefreshOutcome::AlreadyRefreshing);
        };
        let meta = meta::read_state(self.folder.control())?;
        let status = self.status_from(&meta, self.clock.now_ms())?;
        if !force && matches!(status, SignInStatus::SignedIn { .. }) {
            return Ok(RefreshOutcome::NotNeeded);
        }
        let current_account = match &status {
            SignInStatus::SignedIn { account, .. } | SignInStatus::Expired { account, .. } => {
                account.clone()
            }
            SignInStatus::SignedOut | SignInStatus::WaitingForUser { .. } => {
                return Err(SignInError::NotSignedIn);
            }
        };
        self.provider.prepare(self.folder.signin())?;
        let started = self.clock.now_ms();
        let ctx = UpstreamContext {
            provider: self.provider.as_ref(),
            settings_home: self.folder.home(),
            signin_folder: self.folder.signin(),
            work: self.folder.work(),
            friend_id: self.folder.friend_id(),
        };
        match self.upstream.refresh(&ctx) {
            Ok(report) => {
                let mut meta = meta::read_state(self.folder.control())?;
                let account = report.account.or(current_account).or(meta.account.clone());
                let expires_at_ms = report
                    .expires_at_ms
                    .unwrap_or_else(|| started.saturating_add(self.config.default_expiry_ms));
                meta.signed_in = true;
                meta.account.clone_from(&account);
                meta.expires_at_ms = Some(expires_at_ms);
                meta.waiting_url = None;
                meta.last_refresh_at_ms = Some(started);
                meta.last_refresh_failed = false;
                meta::write_state(self.folder.control(), &meta)?;
                Ok(RefreshOutcome::Refreshed {
                    account,
                    expires_at_ms,
                })
            }
            Err(e) => {
                let mut meta = meta::read_state(self.folder.control())?;
                meta.last_refresh_failed = true;
                let _ = meta::write_state(self.folder.control(), &meta);
                Err(e)
            }
        }
    }

    /// Forces expiry by editing only the stored expiry timestamp. The
    /// sign-in value in the sharing-only sign-in folder is untouched.
    ///
    /// # Errors
    /// Returns [`SignInError::NotSignedIn`] when there is no sign-in,
    /// [`SignInError::Busy`] when another writer holds the lock, or an I/O or
    /// provider error.
    pub fn force_expire(&self) -> Result<SignInReport, SignInError> {
        self.folder.ensure_dirs()?;
        let now = self.clock.now_ms();
        let Some(lock) = lock::acquire(
            &self.folder.lock_path(),
            self.folder.control(),
            LockPurpose::ForceExpire,
            now,
            self.config.lease_ttl_ms,
            self.config.lock_wait,
        )?
        else {
            return Err(SignInError::Busy);
        };
        let mut meta = meta::read_state(self.folder.control())?;
        match self.status_from(&meta, now)? {
            SignInStatus::SignedOut | SignInStatus::WaitingForUser { .. } => {
                return Err(SignInError::NotSignedIn);
            }
            SignInStatus::SignedIn { account, .. } | SignInStatus::Expired { account, .. } => {
                meta.version = 1;
                meta.signed_in = true;
                if let Some(account) = account {
                    meta.account = Some(account);
                }
                meta.expires_at_ms = Some(now);
                meta.waiting_url = None;
                meta::write_state(self.folder.control(), &meta)?;
            }
        }
        drop(lock);
        self.report()
    }

    /// Signs out: clears the sharing home and work folder, resets state and
    /// keeps the folder ready for a new one-time sign-in.
    ///
    /// # Errors
    /// Returns [`SignInError::Busy`] while another writer holds the lock, or
    /// an I/O error.
    pub fn sign_out(&self) -> Result<(), SignInError> {
        self.folder.ensure_dirs()?;
        let now = self.clock.now_ms();
        let Some(_lock) = lock::acquire(
            &self.folder.lock_path(),
            self.folder.control(),
            LockPurpose::SignOut,
            now,
            self.config.lease_ttl_ms,
            self.config.lock_wait,
        )?
        else {
            return Err(SignInError::Busy);
        };
        self.clear_box_folders()?;
        meta::write_state(self.folder.control(), &StoredState::default())?;
        meta::cleanup_temp_files(self.folder.control())?;
        Ok(())
    }

    /// Signs out and removes this agent/friend folder completely.
    ///
    /// # Errors
    /// Returns [`SignInError::Busy`] while another writer holds the lock, or
    /// an I/O error.
    pub fn teardown(self) -> Result<(), SignInError> {
        self.folder.ensure_dirs()?;
        let now = self.clock.now_ms();
        let Some(lock) = lock::acquire(
            &self.folder.lock_path(),
            self.folder.control(),
            LockPurpose::SignOut,
            now,
            self.config.lease_ttl_ms,
            self.config.lock_wait,
        )?
        else {
            return Err(SignInError::Busy);
        };
        self.clear_box_folders()?;
        fs_util::remove_file_if_exists(&self.folder.state_path())?;
        meta::cleanup_temp_files(self.folder.control())?;
        drop(lock);
        fs_util::remove_tree(self.folder.container())?;
        Ok(())
    }
}

impl BoxSignIn {
    fn check_context(&self, context: &SignInContext) -> Result<(), BoxError> {
        let expected = self.folder.signin();
        let given = &context.sign_in_folder;
        let matches = given == expected
            || match (fs::canonicalize(given), fs::canonicalize(expected)) {
                (Ok(left), Ok(right)) => left == right,
                _ => false,
            };
        if !matches {
            return Err(BoxError::Invalid(format!(
                "sign-in folder {} is not this manager's sharing sign-in folder {}",
                given.display(),
                expected.display()
            )));
        }
        Ok(())
    }
}

impl X0SignIn for BoxSignIn {
    fn state(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        self.check_context(context)?;
        let report = self.report().map_err(|e| BoxError::SignIn(e.to_string()))?;
        Ok(match report.status {
            SignInStatus::SignedOut | SignInStatus::Expired { .. } => SignInState::SignedOut,
            SignInStatus::WaitingForUser { .. } => SignInState::NeedsAttention,
            SignInStatus::SignedIn { .. } => SignInState::SignedIn,
        })
    }

    fn start(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        self.check_context(context)?;
        self.start_sign_in()
            .map_err(|e| BoxError::SignIn(e.to_string()))?;
        self.state(context)
    }
}
