//! Friend-file transfer rules (Phase 3): any file type, one size cap, and
//! the storage accounting every side uses.
//!
//! The rules are deliberately about **bytes**, not file types. A friend's
//! file is an opaque byte string: no parser, previewer, archive reader or
//! executable ever runs on it in Batonly, and its name and extension are
//! only a label for the friend. `media_type_for` and the media type on
//! [`FriendFile`] are an advisory hint for display; they never decide
//! whether a file is accepted, and they never start anything.
//!
//! - [`check_friend_file_name`]: the display name, at most
//!   [`FRIEND_FILE_NAME_MAX_BYTES`] UTF-8 bytes, no control character, no
//!   path separator and not `.` or `..`. It is never used as a path by
//!   these rules; a storage layer writes under its own opaque name and
//!   keeps this one as metadata.
//! - [`check_friend_file`] / [`check_friend_file_meta`]: one file, at most
//!   [`FRIEND_FILE_MAX_BYTES`] bytes. Empty files are valid. Size is
//!   checked before the name, so an oversized file is always
//!   `file.too_large`.
//! - [`check_friend_task_files`]: up to [`FRIEND_FILES_MAX_PER_TASK`] files
//!   and [`FRIEND_TASK_FILES_MAX_BYTES`] bytes in one task.
//! - [`FriendStorageAccounting`] / [`MemoryFriendStorage`] and
//!   [`check_storage_room`]: per-friend and aggregate byte/file storage
//!   accounting. The relay and the owner's computer each plug their own
//!   durable store into the same trait (or call the pure check inside
//!   their transaction).
//! - [`FriendFileSealer`] / [`FriendFileOpener`]: streaming seal and open
//!   wrappers around [`crate::blob`] that enforce the same per-file cap
//!   while sealing/opening. The blob layer authenticates every chunk and
//!   checks the plaintext size and SHA-256 before `finish` succeeds.
//!
//! Refusal codes are stable, dotted codes:
//! `file.too_large`, `file.name`, `file.too_many`, `file.total_too_large`,
//! `file.per_friend_full` and `file.aggregate_full`.
//!
//! The old text-only card path (`cards::CARD_FILE_BYTES`) and the relay's
//! current page setting are unchanged until the slices that wire this
//! contract into the page, connector and relay land; the new cap and
//! accounting are exported here for them.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::blob::{BlobCryptoError, BlobOpener, BlobRef, BlobSealer, BlobSecret};

/// The largest friend file, bytes: 64 MiB. One sealed file fits inside
/// the relay's default 128 MiB blob limit with room for its header and
/// authentication tags.
pub const FRIEND_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// A friend's file name, at most, in UTF-8 bytes (the usual file-system
/// limit for one name).
pub const FRIEND_FILE_NAME_MAX_BYTES: usize = 255;

/// The most files one task may carry.
pub const FRIEND_FILES_MAX_PER_TASK: u64 = 4;

/// The most bytes of all files in one task together.
pub const FRIEND_TASK_FILES_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// The most bytes one friend's stored files may hold on the owner's
/// computer (or one friend device's blobs at the relay).
pub const FRIEND_STORAGE_PER_FRIEND_BYTES: u64 = 256 * 1024 * 1024;

/// The most stored files one friend may hold.
pub const FRIEND_STORAGE_PER_FRIEND_FILES: u64 = 32;

/// The most bytes all friends' stored files may hold together.
pub const FRIEND_STORAGE_TOTAL_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// The most stored files all friends may hold together.
pub const FRIEND_STORAGE_TOTAL_FILES: u64 = 1000;

/// Text formats sent with an `application/` media type.
pub const TEXT_APPLICATION_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/toml",
];

/// All limits a friend-file transfer and its storage use.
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
            Self::TooLarge => "the file is over the allowed size limit",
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

/// The media type for a file name, by extension; `application/octet-stream`
/// for anything unknown. This is an advisory label only: any extension is
/// accepted as opaque bytes.
#[must_use]
pub fn media_type_for(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" | "text" | "rs" | "py" | "js" | "ts" | "sh" | "toml" | "c" | "h" | "go"
        | "java" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "text/xml",
        "yaml" | "yml" => "text/yaml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    }
}

/// Whether `media` (parameters and case ignored) is a text kind: `text/*`
/// or one of [`TEXT_APPLICATION_TYPES`]. Used only to decide whether a page
/// may display a returned file as text, never to gate an attachment.
#[must_use]
pub fn is_text_type(media: &str) -> bool {
    let media = media
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    media
        .strip_prefix("text/")
        .is_some_and(|sub| !sub.is_empty())
        || TEXT_APPLICATION_TYPES.contains(&media.as_str())
}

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

/// Check a friend's file against the standard limits: its size first,
/// then its name. Its bytes may be any value (text, binary, executable
/// format or empty); nothing is parsed, opened or run.
///
/// # Errors
///
/// [`FriendFileRefusal::TooLarge`] or [`FriendFileRefusal::Name`].
pub fn check_friend_file(name: &str, bytes: &[u8]) -> Result<FriendFile, FriendFileRefusal> {
    check_friend_file_with(name, bytes, &FriendFileLimits::STANDARD)
}

/// As [`check_friend_file`], with caller-given limits (tests, or a relay
/// setting that differs from the standard).
///
/// # Errors
///
/// [`FriendFileRefusal::TooLarge`] or [`FriendFileRefusal::Name`].
pub fn check_friend_file_with(
    name: &str,
    bytes: &[u8],
    limits: &FriendFileLimits,
) -> Result<FriendFile, FriendFileRefusal> {
    check_friend_file_meta(name, bytes.len() as u64, limits)
}

/// Check the count and total bytes of one task's files. Each file is
/// checked by [`check_friend_file_meta`] or [`check_friend_file`] as it is
/// taken; this checks the task-wide caps afterwards.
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
/// per-friend cap first, then the aggregate cap, matching the order used by
/// [`MemoryFriendStorage`] and the relay's blob quota.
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

/// Storage accounting for friend files, implemented by an in-memory ledger
/// ([`MemoryFriendStorage`]) or by a durable store (relay blob index, the
/// owner's computer's friend folders).
pub trait FriendStorageAccounting {
    /// Current usage for `friend` and all friends together.
    fn usage(&self, friend: &str) -> FriendStorageUsage;

    /// Reserve room for one file of `size` bytes for `friend`, or refuse it.
    /// A durable implementation must make the check and insert atomic (one
    /// transaction or lock) so two concurrent files cannot overrun a cap.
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

/// A small in-memory [`FriendStorageAccounting`] for tests, or a process
/// that keeps its files in memory. Durable stores implement the trait over
/// their own transaction instead.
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

/// Streaming seal of one friend's file, enforcing the per-file cap as
/// bytes arrive. Output is the same encrypted blob format as
/// [`crate::blob`]; the returned [`BlobSecret`] carries the size and
/// SHA-256 used to check integrity on open.
pub struct FriendFileSealer {
    inner: BlobSealer,
    max_bytes: u64,
    size: u64,
}

impl fmt::Debug for FriendFileSealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FriendFileSealer")
            .field("max_bytes", &self.max_bytes)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl FriendFileSealer {
    /// A new streaming sealer with a fresh content key.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::Rng`].
    pub fn new(limits: &FriendFileLimits) -> Result<Self, BlobCryptoError> {
        Ok(Self {
            inner: BlobSealer::new()?,
            max_bytes: limits.max_file_bytes,
            size: 0,
        })
    }

    /// Plaintext bytes fed so far.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Add plaintext bytes and append sealed ciphertext to `out`. When
    /// `data` would pass the cap, nothing is written to `out` and
    /// [`BlobCryptoError::TooLarge`] is returned.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::TooLarge`] over the cap.
    pub fn update(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), BlobCryptoError> {
        let next = self
            .size
            .checked_add(data.len() as u64)
            .ok_or(BlobCryptoError::TooLarge)?;
        if next > self.max_bytes {
            return Err(BlobCryptoError::TooLarge);
        }
        self.inner.update(data, out)?;
        self.size = next;
        Ok(())
    }

    /// Seal the last chunk and return the reference material.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::TooLarge`].
    pub fn finish(self, out: &mut Vec<u8>) -> Result<BlobSecret, BlobCryptoError> {
        self.inner.finish(out)
    }
}

/// Streaming open of one friend's file: every chunk authenticates, and
/// `finish` verifies the plaintext size and SHA-256 against the reference.
/// The output is provisional until `finish` succeeds.
pub struct FriendFileOpener {
    inner: BlobOpener,
}

impl fmt::Debug for FriendFileOpener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FriendFileOpener")
            .field("ciphertext_len", &self.ciphertext_len())
            .finish_non_exhaustive()
    }
}

impl FriendFileOpener {
    /// Open `r` under `limits`. Refuses a reference whose plaintext size is
    /// over the cap before any ciphertext is read.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::Malformed`] or [`BlobCryptoError::TooLarge`].
    pub fn new(r: &BlobRef, limits: &FriendFileLimits) -> Result<Self, BlobCryptoError> {
        Ok(Self {
            inner: BlobOpener::new(r, limits.max_file_bytes)?,
        })
    }

    /// The exact ciphertext length required.
    #[must_use]
    pub fn ciphertext_len(&self) -> u64 {
        self.inner.ciphertext_len()
    }

    /// Add ciphertext and append authenticated plaintext chunks to `out`.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::Decrypt`] on tampering or extra bytes.
    pub fn update(&mut self, ciphertext: &[u8], out: &mut Vec<u8>) -> Result<(), BlobCryptoError> {
        self.inner.update(ciphertext, out)
    }

    /// Open the last chunk, then verify the plaintext size and SHA-256.
    ///
    /// # Errors
    ///
    /// [`BlobCryptoError::Decrypt`] or [`BlobCryptoError::Integrity`].
    pub fn finish(self, out: &mut Vec<u8>) -> Result<(), BlobCryptoError> {
        self.inner.finish(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Timestamp, Uuid7};

    fn small_limits() -> FriendFileLimits {
        FriendFileLimits {
            max_file_bytes: 1024,
            max_files_per_task: 3,
            max_task_bytes: 2 * 1024,
            per_friend_bytes: 2 * 1024,
            per_friend_files: 4,
            total_bytes: 3 * 1024,
            total_files: 5,
        }
    }

    #[test]
    fn the_standard_caps_are_explicit_and_ordered() {
        assert_eq!(FRIEND_FILE_MAX_BYTES, 64 * 1024 * 1024);
        assert_eq!(FRIEND_FILES_MAX_PER_TASK, 4);
        assert_eq!(FRIEND_TASK_FILES_MAX_BYTES, 128 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_PER_FRIEND_BYTES, 256 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_PER_FRIEND_FILES, 32);
        assert_eq!(FRIEND_STORAGE_TOTAL_BYTES, 10 * 1024 * 1024 * 1024);
        assert_eq!(FRIEND_STORAGE_TOTAL_FILES, 1000);
        assert_eq!(FriendFileLimits::default(), FriendFileLimits::STANDARD);
        const {
            assert!(FRIEND_FILE_MAX_BYTES <= FRIEND_TASK_FILES_MAX_BYTES);
            assert!(FRIEND_STORAGE_PER_FRIEND_BYTES <= FRIEND_STORAGE_TOTAL_BYTES);
        }
    }

    #[test]
    fn size_is_checked_before_the_name_and_empty_files_are_allowed() {
        let at = vec![b'a'; 1024];
        assert_eq!(
            check_friend_file_with("notes.txt", &at, &small_limits())
                .expect("at cap")
                .size,
            1024
        );
        let over = vec![b'a'; 1025];
        assert_eq!(
            check_friend_file_with("notes.txt", &over, &small_limits()),
            Err(FriendFileRefusal::TooLarge)
        );
        // Size first: an over-size file with a bad name is still too large.
        assert_eq!(
            check_friend_file_with("bad\nname", &over, &small_limits()),
            Err(FriendFileRefusal::TooLarge)
        );
        // Zero bytes is a valid file; it still counts as one file in storage.
        let empty = check_friend_file("empty.bin", b"").expect("empty file");
        assert_eq!(empty.size, 0);
        assert_eq!(empty.media_type, "application/octet-stream");
        assert_eq!(
            check_friend_file_meta("empty.bin", 0, &small_limits()),
            Ok(empty)
        );
    }

    #[test]
    fn the_standard_limit_is_one_byte_over_64_mib() {
        assert!(
            check_friend_file_meta("a", FRIEND_FILE_MAX_BYTES, &FriendFileLimits::STANDARD).is_ok()
        );
        assert_eq!(
            check_friend_file_meta("a", FRIEND_FILE_MAX_BYTES + 1, &FriendFileLimits::STANDARD),
            Err(FriendFileRefusal::TooLarge)
        );
    }

    #[test]
    fn any_type_is_opaque_and_never_gated_by_extension_or_content() {
        let cases: &[(&str, &[u8], &str)] = &[
            ("report.pdf", b"%PDF-1.7\x00\xff", "application/pdf"),
            (
                "photo.PNG",
                &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
                "image/png",
            ),
            (
                "payload.exe",
                b"MZ\x90\x00\x03\x00\x00\x00",
                "application/octet-stream",
            ),
            (
                "run.command",
                b"#!/bin/sh\necho pwned\n",
                "application/octet-stream",
            ),
            ("script.sh", b"#!/bin/sh\n", "text/plain"),
            (
                "archive.zip",
                &[0x50, 0x4b, 0x03, 0x04, 0xff, 0xfe],
                "application/octet-stream",
            ),
            ("no-extension", &[0, 1, 2, 255], "application/octet-stream"),
            ("a.txt", &[0xff, 0xfe, 0x00], "text/plain"),
        ];
        for (name, bytes, media) in cases {
            let f = check_friend_file(name, bytes).expect(name);
            assert_eq!(f.media_type, *media, "{name}");
            assert_eq!(f.size, bytes.len() as u64, "{name}");
            assert_eq!(f.name, *name, "the name stays opaque, not normalised");
        }
        // Advisory text helper is for display only; binary is still accepted.
        assert!(is_text_type("text/plain; charset=utf-8"));
        assert!(is_text_type("Application/JSON"));
        assert!(!is_text_type("text/"));
        assert!(!is_text_type("application/pdf"));
        assert!(!is_text_type("application/octet-stream"));
    }

    #[test]
    fn odd_names_are_accepted_as_labels_and_path_shapes_are_refused() {
        for name in [
            " notes.txt",
            "notes .txt ",
            "üñïçødé-📄.bin",
            "..hidden",
            ".txt",
            "a b\tno", // tab is a control: handled below
        ] {
            let ok = check_friend_file_name(name);
            if name.contains('\t') {
                assert_eq!(ok, Err(FriendFileRefusal::Name), "{name:?}");
            } else {
                assert_eq!(ok, Ok(()), "{name:?}");
            }
        }
        for name in [
            "",
            ".",
            "..",
            "a/b.txt",
            "a\\b.txt",
            "/absolute",
            "line\nbreak.txt",
            "del\u{7f}.txt",
            "c1\u{85}.txt",
        ] {
            assert_eq!(
                check_friend_file_name(name),
                Err(FriendFileRefusal::Name),
                "{name:?}"
            );
        }
        let long = format!("{}.txt", "a".repeat(252));
        assert_eq!(long.len(), 256);
        assert_eq!(check_friend_file_name(&long), Err(FriendFileRefusal::Name));
        assert_eq!(check_friend_file_name(&long[1..]), Ok(()));
    }

    #[test]
    fn refusal_codes_are_stable_and_fixed() {
        let cases = [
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
        ];
        for (r, code) in cases {
            assert_eq!(r.code(), code);
            assert_ne!(r.detail(), "");
            assert_eq!(r.to_string(), r.detail());
        }
    }

    #[test]
    fn task_caps_count_files_and_total_bytes() {
        let limits = small_limits();
        let one = FriendFile {
            name: "a".into(),
            media_type: "application/octet-stream",
            size: 1024,
        };
        let fit = FriendFile {
            size: 600,
            ..one.clone()
        };
        assert_eq!(
            check_friend_task_files(&[fit.clone(), fit.clone(), fit], &limits),
            Ok(())
        );
        assert_eq!(
            check_friend_task_files(
                &[one.clone(), one.clone(), one.clone(), one.clone()],
                &limits
            ),
            Err(FriendFileRefusal::TooMany)
        );
        // Four files is over max_files_per_task, even if small.
        let small = FriendFile {
            size: 1,
            ..one.clone()
        };
        assert_eq!(
            check_friend_task_files(
                &[small.clone(), small.clone(), small.clone(), small.clone()],
                &limits
            ),
            Err(FriendFileRefusal::TooMany)
        );
        // Three files within the count, over the task total.
        let half = FriendFile { size: 1024, ..one };
        let mut limits2 = limits;
        limits2.max_files_per_task = 4;
        assert_eq!(
            check_friend_task_files(&[half.clone(), half.clone(), half], &limits2),
            Err(FriendFileRefusal::TotalTooLarge)
        );
    }

    #[test]
    fn storage_accounts_per_friend_and_aggregate() {
        let limits = FriendFileLimits {
            max_file_bytes: 600,
            max_files_per_task: 4,
            max_task_bytes: 1200,
            per_friend_bytes: 1000,
            per_friend_files: 3,
            total_bytes: 1500,
            total_files: 4,
        };
        let mut s = MemoryFriendStorage::new(limits);
        s.reserve("friend-a", 600).expect("a1");
        s.reserve("friend-a", 400).expect("a2");
        assert_eq!(s.friend_totals("friend-a"), (1000, 2));
        assert_eq!(s.totals(), (1000, 2));
        // Per-friend byte cap.
        assert_eq!(
            s.reserve("friend-a", 1),
            Err(FriendFileRefusal::PerFriendStorageFull)
        );
        // Friend B fits in its own cap but not past the aggregate cap.
        assert_eq!(
            s.reserve("friend-b", 600),
            Err(FriendFileRefusal::AggregateStorageFull)
        );
        s.reserve("friend-b", 500).expect("b1");
        assert_eq!(s.totals(), (1500, 3));
        assert_eq!(
            s.reserve("friend-b", 1),
            Err(FriendFileRefusal::AggregateStorageFull)
        );
        // File count caps: per friend first, then aggregate.
        let mut l = limits;
        l.per_friend_files = 2;
        l.total_files = 4;
        let mut c = MemoryFriendStorage::new(l);
        c.reserve("a", 1).expect("1");
        c.reserve("a", 1).expect("2");
        assert_eq!(
            c.reserve("a", 0),
            Err(FriendFileRefusal::PerFriendStorageFull)
        );
        c.reserve("b", 1).expect("b1");
        c.reserve("c", 1).expect("c1");
        assert_eq!(
            c.reserve("d", 0),
            Err(FriendFileRefusal::AggregateStorageFull)
        );
        // A file over the per-file cap is TooLarge before any usage.
        assert_eq!(c.reserve("e", 601), Err(FriendFileRefusal::TooLarge));
        // Release gives room back and clamps at zero.
        s.release("friend-a", 400);
        assert_eq!(s.friend_totals("friend-a"), (600, 1));
        assert_eq!(s.totals(), (1100, 2));
        s.reserve("friend-b", 400).expect("released room");
        s.release("friend-a", 10_000);
        s.release("missing", 100);
        assert_eq!(s.friend_totals("friend-a"), (0, 0));
        assert_eq!(s.usage("friend-a").total_bytes, 900);
        assert_eq!(s.usage("friend-a").total_files, 2);
        // The pure check agrees with the ledger.
        assert_eq!(
            check_storage_room(
                &limits,
                FriendStorageUsage {
                    friend_bytes: 1000,
                    friend_files: 1,
                    total_bytes: 1000,
                    total_files: 1,
                },
                1,
            ),
            Err(FriendFileRefusal::PerFriendStorageFull)
        );
    }

    #[test]
    fn zero_byte_files_use_no_bytes_but_do_use_a_file_slot() {
        let limits = FriendFileLimits {
            max_file_bytes: 10,
            max_files_per_task: 1,
            max_task_bytes: 10,
            per_friend_bytes: 10,
            per_friend_files: 1,
            total_bytes: 10,
            total_files: 1,
        };
        let mut s = MemoryFriendStorage::new(limits);
        s.reserve("friend", 0).expect("empty file slot");
        assert_eq!(s.usage("friend").friend_files, 1);
        assert_eq!(s.usage("friend").friend_bytes, 0);
        assert_eq!(
            s.reserve("friend", 0),
            Err(FriendFileRefusal::PerFriendStorageFull)
        );
    }

    fn fixed_ref(secret: &BlobSecret) -> BlobRef {
        let id: Uuid7 = "019a7a3e-6000-7000-8000-0000000000b1".parse().expect("id");
        secret.to_ref(&id, Timestamp::from_unix_millis(1_794_492_150_000))
    }

    #[test]
    fn streaming_seal_and_open_check_cap_hash_and_tampering() {
        let limits = FriendFileLimits {
            max_file_bytes: 1000,
            ..FriendFileLimits::STANDARD
        };
        // Any bytes, including an executable-looking header and NULs.
        let plain: Vec<u8> = (0..1000u32)
            .map(|i| u8::try_from(i * 37 % 256).expect("byte"))
            .collect();
        assert_eq!(*plain.first().expect("non-empty"), 0);
        let mut ct = Vec::new();
        let mut sealer = FriendFileSealer::new(&limits).expect("sealer");
        for chunk in plain.chunks(31) {
            sealer.update(chunk, &mut ct).expect("within cap");
        }
        assert_eq!(sealer.size(), 1000);
        let secret = sealer.finish(&mut ct).expect("finish");
        assert_eq!(secret.size, 1000);
        let r = fixed_ref(&secret);
        assert_eq!(ct.len() as u64, r.ciphertext_len().expect("len"));

        let mut opener = FriendFileOpener::new(&r, &limits).expect("opener");
        assert_eq!(opener.ciphertext_len(), ct.len() as u64);
        let mut out = Vec::new();
        for chunk in ct.chunks(113) {
            opener.update(chunk, &mut out).expect("chunk");
        }
        opener.finish(&mut out).expect("integrity");
        assert_eq!(out, plain);

        // One byte over the cap: refused before any output is written.
        let mut over = Vec::new();
        let mut sealer = FriendFileSealer::new(&limits).expect("sealer");
        assert_eq!(
            sealer.update(&[1; 1001], &mut over),
            Err(BlobCryptoError::TooLarge)
        );
        assert_eq!(over.len(), 0);
        // A second chunk past the cap is refused too.
        let mut ct2 = Vec::new();
        let mut sealer = FriendFileSealer::new(&limits).expect("sealer");
        sealer.update(&[1; 900], &mut ct2).expect("first");
        let before = ct2.len();
        assert_eq!(
            sealer.update(&[1; 101], &mut ct2),
            Err(BlobCryptoError::TooLarge)
        );
        assert_eq!(ct2.len(), before);

        // Tampering fails authentication; changing the reference hash fails
        // integrity; a reference over the cap fails before reading.
        let mut bad = ct.clone();
        bad[30] ^= 1;
        let mut opener = FriendFileOpener::new(&r, &limits).expect("opener");
        let mut out = Vec::new();
        let mut failed = false;
        for chunk in bad.chunks(113) {
            if opener.update(chunk, &mut out).is_err() {
                failed = true;
                break;
            }
        }
        if !failed {
            assert_eq!(opener.finish(&mut out), Err(BlobCryptoError::Decrypt));
        }
        let mut wrong_hash = r.clone();
        wrong_hash.sha256 = crate::types::b64u_encode([0u8; 32]);
        let mut opener = FriendFileOpener::new(&wrong_hash, &limits).expect("opener");
        let mut out = Vec::new();
        opener.update(&ct, &mut out).expect("decrypts");
        assert_eq!(opener.finish(&mut out), Err(BlobCryptoError::Integrity));
        let mut too_small = limits;
        too_small.max_file_bytes = 999;
        assert_eq!(
            FriendFileOpener::new(&r, &too_small).map(|_| ()),
            Err(BlobCryptoError::TooLarge)
        );
    }
}
