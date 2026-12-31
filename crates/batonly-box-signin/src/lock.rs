//! Single-writer lock and lease record for one sharing folder.
//!
//! An OS file lock on `control/refresh.lock` is the authority: the operating
//! system releases it if the writer crashes, and only one writer can hold it
//! across threads and processes. While it is held, `control/refresh.lease`
//! records the holder, purpose and lease times for state reporting and
//! cleanup. A lease left behind by a crashed writer is overwritten by the
//! next holder once it takes the OS lock.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::SignInError;
use crate::fs_util;
use crate::meta::{self, LeaseInfo};

static HOLDER_SEQ: AtomicU64 = AtomicU64::new(0);

/// How long a caller waits for a `WouldBlock` lock with no lease record to
/// clear. A child forked while another thread held the lock can keep the
/// inherited `flock` descriptor briefly until `exec` closes it; the lock
/// owner removes its lease before releasing the lock, so this transient case
/// has no lease. A real writer writes its lease as soon as it takes the lock.
const TRANSIENT_LOCK_GRACE: Duration = Duration::from_millis(100);

/// Why the single writer is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockPurpose {
    Refresh,
    SignIn,
    SignOut,
    ForceExpire,
}

impl LockPurpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::SignIn => "sign_in",
            Self::SignOut => "sign_out",
            Self::ForceExpire => "force_expire",
        }
    }
}

pub(crate) struct RefreshLock {
    file: File,
    control: PathBuf,
    holder: String,
}

impl Drop for RefreshLock {
    fn drop(&mut self) {
        meta::remove_lease_if_holder(&self.control, &self.holder);
        // The lease is gone before the file lock is released when this
        // value's fields drop; the file stays open until then.
        let _ = &self.file;
    }
}

pub(crate) fn new_holder_id(now_ms: u64) -> String {
    let seq = HOLDER_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{now_ms}-{seq}", std::process::id())
}

/// Tries to take the single-writer lock, waiting at most `wait`.
///
/// Returns `Ok(None)` when another writer still holds it after the wait.
pub(crate) fn acquire(
    lock_path: &Path,
    control: &Path,
    purpose: LockPurpose,
    now_ms: u64,
    lease_ttl_ms: u64,
    wait: Duration,
) -> Result<Option<RefreshLock>, SignInError> {
    let file = fs_util::open_private_rw(lock_path)?;
    let started = Instant::now();
    let deadline = started + wait;
    let transient_deadline = started + TRANSIENT_LOCK_GRACE;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                let now = Instant::now();
                let no_lease = matches!(meta::read_lease(control), Ok(None));
                let transient = no_lease && now < transient_deadline;
                if now >= deadline && !transient {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    let holder = new_holder_id(now_ms);
    let lease = LeaseInfo {
        holder: holder.clone(),
        purpose: purpose.as_str().to_owned(),
        acquired_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(lease_ttl_ms),
    };
    meta::write_lease(control, &lease)?;
    Ok(Some(RefreshLock {
        file,
        control: control.to_path_buf(),
        holder,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holder_ids_are_unique() {
        assert_ne!(new_holder_id(1), new_holder_id(1));
    }
}
