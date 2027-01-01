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

/// How long a retry waits before trying the lock again.
const RETRY_POLL: Duration = Duration::from_millis(5);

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
    acquire_with(
        lock_path,
        control,
        purpose,
        now_ms,
        lease_ttl_ms,
        wait,
        Some(TRANSIENT_LOCK_GRACE),
        || std::thread::sleep(RETRY_POLL),
    )
}

/// [`acquire`] with the retry pause and transient grace given, so the retry
/// decisions can be tested synchronously without threads or time margins.
/// `transient_grace: None` means a no-lease `WouldBlock` is always retried,
/// which lets a test release the holder from the retry seam itself without a
/// clock; production always passes a bounded grace.
#[allow(clippy::too_many_arguments)]
fn acquire_with<F>(
    lock_path: &Path,
    control: &Path,
    purpose: LockPurpose,
    now_ms: u64,
    lease_ttl_ms: u64,
    wait: Duration,
    transient_grace: Option<Duration>,
    mut retry_wait: F,
) -> Result<Option<RefreshLock>, SignInError>
where
    F: FnMut(),
{
    let file = fs_util::open_private_rw(lock_path)?;
    let started = Instant::now();
    let deadline = started + wait;
    let transient_deadline = transient_grace.map(|grace| started + grace);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                let now = Instant::now();
                let no_lease = matches!(meta::read_lease(control), Ok(None));
                let transient =
                    no_lease && transient_deadline.is_none_or(|deadline| now < deadline);
                if now >= deadline && !transient {
                    return Ok(None);
                }
                retry_wait();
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

    fn control_and_lock() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        let lock_path = control.join("refresh.lock");
        (dir, control, lock_path)
    }

    #[test]
    fn holder_ids_are_unique() {
        assert_ne!(new_holder_id(1), new_holder_id(1));
    }

    /// A no-lease transient holder is retried with zero `wait` and then
    /// acquired. The holder is released synchronously from the retry seam,
    /// so the result does not depend on a thread being scheduled or on a
    /// wall-clock grace margin.
    #[test]
    fn transient_no_lease_lock_is_retried_and_acquired() {
        let (_dir, control, lock_path) = control_and_lock();
        let held = fs_util::open_private_rw(&lock_path).unwrap();
        held.try_lock().unwrap();
        let mut held = Some(held);
        let mut waits = 0_u32;
        let got = acquire_with(
            &lock_path,
            &control,
            LockPurpose::SignIn,
            1_000_000,
            50_000,
            Duration::ZERO,
            None,
            || {
                waits += 1;
                drop(held.take());
            },
        )
        .unwrap()
        .expect("the transient holder was retried and the lock was acquired");
        assert_eq!(waits, 1, "one WouldBlock retry released the holder");
        let lease = meta::read_lease(&control)
            .unwrap()
            .expect("the new holder wrote its lease");
        assert_eq!(lease.purpose, "sign_in");
        assert_eq!(lease.acquired_at_ms, 1_000_000);
        drop(got);
        assert!(
            meta::read_lease(&control).unwrap().is_none(),
            "the lease is removed when the holder drops"
        );
    }

    /// A real writer holds both the OS lock and a lease: no retry, no Busy
    /// leak, deterministic without any wait.
    #[test]
    fn lease_holding_lock_is_not_retried() {
        let (_dir, control, lock_path) = control_and_lock();
        let held = fs_util::open_private_rw(&lock_path).unwrap();
        held.try_lock().unwrap();
        meta::write_lease(
            &control,
            &LeaseInfo {
                holder: "other".to_owned(),
                purpose: "sign_in".to_owned(),
                acquired_at_ms: 1_000_000,
                expires_at_ms: 1_050_000,
            },
        )
        .unwrap();
        let mut waits = 0_u32;
        let got = acquire_with(
            &lock_path,
            &control,
            LockPurpose::SignIn,
            1_000_000,
            50_000,
            Duration::ZERO,
            None,
            || waits += 1,
        )
        .unwrap();
        assert!(got.is_none(), "a lease-holding writer is Busy at once");
        assert_eq!(waits, 0, "no retry happens while a lease is present");
        drop(held);
    }

    /// With no lease and no transient grace left, the lock is refused rather
    /// than retried forever.
    #[test]
    fn no_lease_lock_without_grace_is_refused() {
        let (_dir, control, lock_path) = control_and_lock();
        let held = fs_util::open_private_rw(&lock_path).unwrap();
        held.try_lock().unwrap();
        let mut waits = 0_u32;
        let got = acquire_with(
            &lock_path,
            &control,
            LockPurpose::SignIn,
            1_000_000,
            50_000,
            Duration::ZERO,
            Some(Duration::ZERO),
            || waits += 1,
        )
        .unwrap();
        assert!(got.is_none());
        assert_eq!(waits, 0);
        assert!(meta::read_lease(&control).unwrap().is_none());
        drop(held);
    }
}
