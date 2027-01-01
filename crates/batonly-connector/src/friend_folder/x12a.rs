//! Slice-local stand-in for X12a's `batonly_core::file` contract.
//!
//! X12a (friend files: core rules for any type and the new size cap) is not
//! merged on `feature/phase3-claude-code-mac` when X12d is built. This module
//! copies only the planned X12a constants, metadata checks, refusal codes and
//! storage-accounting trait that the connector's friend-folder placement uses,
//! so X12d builds and its tests run now. It is not a second source of truth:
//! when X12a merges, delete this module and import these items from
//! `batonly_core::file` instead. Do not add rules here that are not in X12a.
//!
//! Rules copied from the planned X12a interface:
//! - any file type is an opaque byte string; nothing is parsed or run;
//! - size is checked before the name;
//! - one file at most 64 MiB, at most 4 files and 128 MiB in one task;
//! - storage caps: 256 MiB / 32 files per friend, 10 GiB / 1000 files total;
//! - names are display labels: non-empty, at most 255 UTF-8 bytes, no control
//!   character, no `/` or `\`, not `.` or `..`;
//! - refusal codes: `file.too_large`, `file.name`, `file.too_many`,
//!   `file.total_too_large`, `file.per_friend_full`, `file.aggregate_full`.

use std::collections::BTreeMap;
use std::fmt;

use batonly_core::file::media_type_for;

/// The largest friend file, bytes: 64 MiB.
pub const FRIEND_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// A friend's file name, at most, in UTF-8 bytes.
pub const FRIEND_FILE_NAME_MAX_BYTES: usize = 255;

/// The most files one task may carry.
pub const FRIEND_FILES_MAX_PER_TASK: u64 = 4;

/// The most bytes of all files in one task together.
pub const FRIEND_TASK_FILES_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// The most bytes one friend's stored files may hold on the owner's computer.
pub const FRIEND_STORAGE_PER_FRIEND_BYTES: u64 = 256 * 1024 * 1024;

/// The most stored files one friend may hold.
pub const FRIEND_STORAGE_PER_FRIEND_FILES: u64 = 32;

/// The most bytes all friends' stored files may hold together.
pub const FRIEND_STORAGE_TOTAL_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// The most stored files all friends may hold together.
pub const FRIEND_STORAGE_TOTAL_FILES: u64 = 1000;

/// All limits a friend-file placement or its storage accounting uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FriendFileLimits {
    /// Largest single file, bytes.
    pub max_file_bytes: u64,
    /// Most files in one task.
    pub max_files_per_task: u64,
    /// Most bytes of all files in one task together.
    pub max_task_bytes: u64,
    /// Most stored bytes for one friend.
    pub per_friend_bytes: u64,
    /// Most stored files for one friend.
    pub per_friend_files: u64,
    /// Most stored bytes for all friends together.
    pub total_bytes: u64,
    /// Most stored files for all friends together.
    pub total_files: u64,
}

impl FriendFileLimits {
    /// The standard Phase 3 values above.
    pub const STANDARD: Self = Self {
        max_file_bytes: FRIEND_FILE_MAX_BYTES,
        max_files_per_task: FRIEND_FILES_MAX_PER_TASK,
        max_task_bytes: FRIEND_TASK_FILES_MAX_BYTES,
        per_friend_bytes: FRIEND_STORAGE_PER_FRIEND_BYTES,
        per_friend_files: FRIEND_STORAGE_PER_FRIEND_FILES,
        total_bytes: FRIEND_STORAGE_TOTAL_BYTES,
        total_files: FRIEND_STORAGE_TOTAL_FILES,
    };
}

impl Default for FriendFileLimits {
    fn default() -> Self {
        Self::STANDARD
    }
}

/// A checked friend file's metadata: its validated label, advisory media
/// type and byte size. The bytes themselves stay opaque.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendFile {
    /// The display name, validated by [`check_friend_file_name`]. Never a
    /// filesystem path.
    pub name: String,
    /// Advisory media type from the file name; never gates acceptance and
    /// never starts a parser or executable.
    pub media_type: &'static str,
    /// Plaintext size, bytes.
    pub size: u64,
}

/// Why a friend's file or its storage is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendFileRefusal {
    /// Over the per-file limit.
    TooLarge,
    /// Its name is empty, over [`FRIEND_FILE_NAME_MAX_BYTES`], holds a
    /// control character, a path separator, or is `.` or `..`.
    Name,
    /// More files in one task than allowed.
    TooMany,
    /// The files in one task add up to more than allowed.
    TotalTooLarge,
    /// This friend's storage limit (bytes or file count) is reached.
    PerFriendStorageFull,
    /// All friends' storage limit (bytes or file count) is reached.
    AggregateStorageFull,
}

impl FriendFileRefusal {
    /// A stable code: `file.too_large`, `file.name`, `file.too_many`,
    /// `file.total_too_large`, `file.per_friend_full`,
    /// `file.aggregate_full`.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::TooLarge => "file.too_large",
            Self::Name => "file.name",
            Self::TooMany => "file.too_many",
            Self::TotalTooLarge => "file.total_too_large",
            Self::PerFriendStorageFull => "file.per_friend_full",
            Self::AggregateStorageFull => "file.aggregate_full",
        }
    }

    /// A fixed reason (never the file's name or content).
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::TooLarge => "the file is over 64 MiB",
            Self::Name => {
                "the file name is empty, too long, holds a control character, a path separator, or is . or .."
            }
            Self::TooMany => "there are too many files in one task",
            Self::TotalTooLarge => "the files in one task add up to too much",
            Self::PerFriendStorageFull => "this friend's stored files are over the limit",
            Self::AggregateStorageFull => "stored files for all friends are over the limit",
        }
    }
}

impl fmt::Display for FriendFileRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail())
    }
}

impl std::error::Error for FriendFileRefusal {}

/// Check a friend's file name as an opaque display label, never a path.
///
/// # Errors
///
/// [`FriendFileRefusal::Name`] when the name is empty, over
/// [`FRIEND_FILE_NAME_MAX_BYTES`], holds a control character, contains `/`
/// or `\`, or is `.` or `..`.
pub fn check_friend_file_name(name: &str) -> Result<(), FriendFileRefusal> {
    if name.is_empty()
        || name.len() > FRIEND_FILE_NAME_MAX_BYTES
        || name.chars().any(char::is_control)
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
    {
        return Err(FriendFileRefusal::Name);
    }
    Ok(())
}

/// Check one file from its name and size without reading its bytes: any
/// type is accepted, zero bytes included. Size is checked before the name.
///
/// # Errors
///
/// [`FriendFileRefusal::TooLarge`] over `limits.max_file_bytes`, then
/// [`FriendFileRefusal::Name`].
pub fn check_friend_file_meta(
    name: &str,
    size: u64,
    limits: &FriendFileLimits,
) -> Result<FriendFile, FriendFileRefusal> {
    if size > limits.max_file_bytes {
        return Err(FriendFileRefusal::TooLarge);
    }
    check_friend_file_name(name)?;
    Ok(FriendFile {
        name: name.to_owned(),
        media_type: media_type_for(name),
        size,
    })
}

/// Check the count and total bytes of one task's files. Each file is checked
/// by [`check_friend_file_meta`] as it is taken; this checks the task-wide
/// caps afterwards.
///
/// # Errors
///
/// [`FriendFileRefusal::TooMany`] then
/// [`FriendFileRefusal::TotalTooLarge`].
pub fn check_friend_task_files(
    files: &[FriendFile],
    limits: &FriendFileLimits,
) -> Result<(), FriendFileRefusal> {
    let count = u64::try_from(files.len()).unwrap_or(u64::MAX);
    if count > limits.max_files_per_task {
        return Err(FriendFileRefusal::TooMany);
    }
    let mut total = 0u64;
    for f in files {
        total = total.saturating_add(f.size);
    }
    if total > limits.max_task_bytes {
        return Err(FriendFileRefusal::TotalTooLarge);
    }
    Ok(())
}

/// Current storage use for one friend and for all friends together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FriendStorageUsage {
    /// Bytes currently stored for this friend.
    pub friend_bytes: u64,
    /// Files currently stored for this friend.
    pub friend_files: u64,
    /// Bytes currently stored for every friend together.
    pub total_bytes: u64,
    /// Files currently stored for every friend together.
    pub total_files: u64,
}

/// Pure storage-room check for one more file of `size` bytes. It checks the
/// per-friend cap first, then the aggregate cap.
///
/// # Errors
///
/// [`FriendFileRefusal::TooLarge`], then
/// [`FriendFileRefusal::PerFriendStorageFull`], then
/// [`FriendFileRefusal::AggregateStorageFull`].
pub fn check_storage_room(
    limits: &FriendFileLimits,
    usage: FriendStorageUsage,
    size: u64,
) -> Result<(), FriendFileRefusal> {
    if size > limits.max_file_bytes {
        return Err(FriendFileRefusal::TooLarge);
    }
    let one = 1u64;
    if usage.friend_bytes.saturating_add(size) > limits.per_friend_bytes
        || usage.friend_files.saturating_add(one) > limits.per_friend_files
    {
        return Err(FriendFileRefusal::PerFriendStorageFull);
    }
    if usage.total_bytes.saturating_add(size) > limits.total_bytes
        || usage.total_files.saturating_add(one) > limits.total_files
    {
        return Err(FriendFileRefusal::AggregateStorageFull);
    }
    Ok(())
}

/// Storage accounting for friend files, implemented by an in-memory ledger or
/// by a durable store (for example the connector's friend folders).
pub trait FriendStorageAccounting {
    /// Current usage for `friend` and all friends together.
    fn usage(&self, friend: &str) -> FriendStorageUsage;

    /// Reserve room for one file of `size` bytes for `friend`, or refuse it.
    /// A durable implementation must make the check and insert atomic.
    ///
    /// # Errors
    ///
    /// [`FriendFileRefusal::TooLarge`],
    /// [`FriendFileRefusal::PerFriendStorageFull`] or
    /// [`FriendFileRefusal::AggregateStorageFull`].
    fn reserve(&mut self, friend: &str, size: u64) -> Result<(), FriendFileRefusal>;

    /// Release `size` bytes that are no longer stored. Releases clamp at
    /// zero; a missing friend is not an error.
    fn release(&mut self, friend: &str, size: u64);
}

/// A small in-memory [`FriendStorageAccounting`] for tests or a process that
/// keeps its files in memory.
#[derive(Debug, Clone)]
pub struct MemoryFriendStorage {
    limits: FriendFileLimits,
    /// friend ID -> (bytes, files).
    friends: BTreeMap<String, (u64, u64)>,
}

impl MemoryFriendStorage {
    /// An empty ledger with `limits`.
    #[must_use]
    pub fn new(limits: FriendFileLimits) -> Self {
        Self {
            limits,
            friends: BTreeMap::new(),
        }
    }

    /// The limits this ledger enforces.
    #[must_use]
    pub fn limits(&self) -> FriendFileLimits {
        self.limits
    }

    /// Bytes and files currently stored for every friend together.
    #[must_use]
    pub fn totals(&self) -> (u64, u64) {
        let mut bytes = 0u64;
        let mut files = 0u64;
        for &(b, f) in self.friends.values() {
            bytes = bytes.saturating_add(b);
            files = files.saturating_add(f);
        }
        (bytes, files)
    }

    /// Bytes and files currently stored for one friend.
    #[must_use]
    pub fn friend_totals(&self, friend: &str) -> (u64, u64) {
        self.friends.get(friend).copied().unwrap_or((0, 0))
    }
}

impl FriendStorageAccounting for MemoryFriendStorage {
    fn usage(&self, friend: &str) -> FriendStorageUsage {
        let (friend_bytes, friend_files) = self.friend_totals(friend);
        let (total_bytes, total_files) = self.totals();
        FriendStorageUsage {
            friend_bytes,
            friend_files,
            total_bytes,
            total_files,
        }
    }

    fn reserve(&mut self, friend: &str, size: u64) -> Result<(), FriendFileRefusal> {
        check_storage_room(&self.limits, self.usage(friend), size)?;
        let entry = self.friends.entry(friend.to_owned()).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(size);
        entry.1 = entry.1.saturating_add(1);
        Ok(())
    }

    fn release(&mut self, friend: &str, size: u64) {
        if let Some(entry) = self.friends.get_mut(friend) {
            entry.0 = entry.0.saturating_sub(size);
            entry.1 = entry.1.saturating_sub(1);
            if entry.0 == 0 && entry.1 == 0 {
                self.friends.remove(friend);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planned_caps_and_codes_match_x12a() {
        assert_eq!(FRIEND_FILE_MAX_BYTES, 64 * 1024 * 1024);
        assert_eq!(FRIEND_FILES_MAX_PER_TASK, 4);
        assert_eq!(FRIEND_TASK_FILES_MAX_BYTES, 128 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_PER_FRIEND_BYTES, 256 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_PER_FRIEND_FILES, 32);
        assert_eq!(FRIEND_STORAGE_TOTAL_BYTES, 10 * 1024 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_TOTAL_FILES, 1000);
        assert_eq!(FriendFileLimits::default(), FriendFileLimits::STANDARD);
        for (r, code) in [
            (FriendFileRefusal::TooLarge, "file.too_large"),
            (FriendFileRefusal::Name, "file.name"),
            (FriendFileRefusal::TooMany, "file.too_many"),
            (FriendFileRefusal::TotalTooLarge, "file.total_too_large"),
            (
                FriendFileRefusal::PerFriendStorageFull,
                "file.per_friend_full",
            ),
            (
                FriendFileRefusal::AggregateStorageFull,
                "file.aggregate_full",
            ),
        ] {
            assert_eq!(r.code(), code);
        }
    }

    #[test]
    fn size_is_checked_before_name_and_any_type_is_valid() {
        let limits = FriendFileLimits {
            max_file_bytes: 10,
            ..FriendFileLimits::STANDARD
        };
        assert_eq!(
            check_friend_file_meta("bad/name", 11, &limits),
            Err(FriendFileRefusal::TooLarge)
        );
        assert_eq!(
            check_friend_file_meta("../x", 1, &limits),
            Err(FriendFileRefusal::Name)
        );
        for name in ["a.exe", "run.command", "no-extension", "üñï.bin"] {
            assert_eq!(
                check_friend_file_meta(name, 0, &limits)
                    .expect("opaque file")
                    .name,
                name
            );
        }
    }
}
