//! Connector-side friend files for a Phase 3 box task (X12d).
//!
//! X5's task run gets a friend's isolated folder from the box launcher (X0),
//! receives a friend's attachments, runs the agent there, and returns its
//! answer and result files. This module owns the connector's file half of that
//! seam:
//!
//! 1. **Put the attachments in the friend folder** ([`FriendFolder::stage_attachments`]):
//!    validate every attachment with the X12a rules, check the task count and
//!    total, reserve per-friend and aggregate storage room in the accounting
//!    ledger, then write each file into `<friend folder>/attachments/` under
//!    its checked display name. Any file type is accepted as opaque bytes;
//!    nothing is parsed, opened by a handler, or executed. Files are created
//!    `0600` (never executable), without following links, and any failure
//!    rolls back files and reservations.
//! 2. **Collect the result files back out** ([`StagedTask::collect_results`]):
//!    read only top-level regular files from `<friend folder>/results/`,
//!    refuse links, hard links (Unix; other platforms have no equivalent
//!    check here), directories and special files, apply the same
//!    per-file, task count/total, per-friend and aggregate rules, remove the
//!    collected files and release their accounting.
//! 3. **Clean up** ([`StagedTask::cleanup`]): remove the task's `attachments/`
//!    and `results/` entries without following links, and release the staged
//!    attachments' accounting. Safe to call after a failure, cancellation or
//!    successful collection.
//!
//! **Integration with X5 task run.** [`run_with_task_runner`] is the seam
//! against X0's real [`batonly_sandbox::boxed::TaskRunner`] interface
//! ([`TaskFile`], [`TaskResult`], [`BoxError`]): it stages the incoming
//! [`TaskFile`]s into the friend folder, calls the task runner with the text
//! and files, collects result files from `results/` and validates any files
//! returned in the [`TaskResult`], and always cleans up on success, failure or
//! cancellation. X5's task run can use that helper or call the same
//! `stage_attachments`/`collect_results`/`cleanup` sequence directly.
//!
//! **X12a dependency.** X12a's new `batonly_core::file` contract is not
//! merged yet either; [`x12a`] is a slice-local copy of its planned constants,
//! refusal codes and storage-accounting trait. Replace it with imports from
//! `batonly_core::file` when X12a lands; see the module docs there.
//!
//! Only these two paths below the friend folder are read, written, or removed:
//! [`ATTACHMENTS_DIR`] and [`RESULTS_DIR`]. Names from a friend are checked by
//! [`x12a::check_friend_file_name`] (no separators, controls, `.`/`..`) and
//! are joined as one final path component; every task subdirectory is
//! verified to be a real directory inside the canonical friend folder, and
//! cleanup unlinks a link in its place instead of following it.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use batonly_sandbox::boxed::{BoxError, TaskResult, TaskRunner};

mod x12a;

pub use batonly_sandbox::boxed::TaskFile;
pub use x12a::{
    FRIEND_FILE_MAX_BYTES, FRIEND_FILE_NAME_MAX_BYTES, FRIEND_FILES_MAX_PER_TASK,
    FRIEND_STORAGE_PER_FRIEND_BYTES, FRIEND_STORAGE_PER_FRIEND_FILES, FRIEND_STORAGE_TOTAL_BYTES,
    FRIEND_STORAGE_TOTAL_FILES, FRIEND_TASK_FILES_MAX_BYTES, FriendFileLimits, FriendFileRefusal,
    FriendStorageAccounting, FriendStorageUsage, MemoryFriendStorage, check_friend_file_name,
    check_storage_room,
};

/// The folder into which a task's attachments are placed, under the friend
/// folder.
pub const ATTACHMENTS_DIR: &str = "attachments";

/// The folder from which a task's result files are collected, under the
/// friend folder.
pub const RESULTS_DIR: &str = "results";

/// Why a friend folder or one of its files was refused.
#[derive(Debug, thiserror::Error)]
pub enum FriendFolderError {
    /// The X12a rule refused the file, its count or size, or storage room.
    #[error("{0}")]
    Refused(#[from] FriendFileRefusal),
    /// A path was a link, left the friend folder, or had the wrong kind.
    #[error("refused: {0}")]
    UnsafePath(&'static str),
    /// Two attachments in one task had the same display name.
    #[error("duplicate file name {0:?}")]
    DuplicateName(String),
    /// An operating-system read/write/remove failed. The error carries no
    /// host path: only the operating system's message, so a friend never
    /// sees where the owner's folder is.
    #[error("friend folder I/O failed: {source}")]
    Io {
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

impl FriendFolderError {
    /// A stable code for callers that report file refusals to a friend:
    /// X12a's dotted code for a rule refusal, `file.failed` otherwise.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Refused(refusal) => refusal.code(),
            Self::UnsafePath(_) | Self::DuplicateName(_) | Self::Io { .. } => "file.failed",
        }
    }
}

fn io_at(_path: &Path, source: io::Error) -> FriendFolderError {
    FriendFolderError::Io { source }
}

/// Whether `name` is one plain path component on this platform, so joining it
/// to a verified folder can only make a direct child (no Windows drive prefix).
fn is_plain_component(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part == std::ffi::OsStr::new(name)
    )
}

fn checked_child_path(parent: &Path, name: &str) -> Result<PathBuf, FriendFolderError> {
    if !is_plain_component(name) {
        return Err(FriendFolderError::UnsafePath(
            "a file name is not one plain path component",
        ));
    }
    let path = parent.join(name);
    if path.parent() != Some(parent) {
        return Err(FriendFolderError::UnsafePath(
            "a task file path leaves its task folder",
        ));
    }
    Ok(path)
}

/// One friend's isolated folder and the limits its task files use.
#[derive(Debug, Clone)]
pub struct FriendFolder {
    root: PathBuf,
    friend: String,
    limits: FriendFileLimits,
}

impl FriendFolder {
    /// Open an existing, absolute friend folder. The folder itself must not be
    /// a symbolic link; its canonical path is kept so every later write can be
    /// checked to stay inside it. The friend ID keys the storage ledger.
    ///
    /// # Errors
    ///
    /// [`FriendFolderError::UnsafePath`] for a relative path, a link or a
    /// non-directory, or [`FriendFolderError::Io`] when it can't be read.
    pub fn open(
        folder: impl AsRef<Path>,
        friend: impl Into<String>,
        limits: FriendFileLimits,
    ) -> Result<Self, FriendFolderError> {
        let friend = friend.into();
        if friend.is_empty() || friend.chars().any(char::is_control) {
            return Err(FriendFolderError::UnsafePath(
                "the friend ID is empty or holds a control character",
            ));
        }
        let folder = folder.as_ref();
        if !folder.is_absolute() {
            return Err(FriendFolderError::UnsafePath(
                "the friend folder path must be absolute",
            ));
        }
        let metadata = fs::symlink_metadata(folder).map_err(|e| io_at(folder, e))?;
        if metadata.file_type().is_symlink() {
            return Err(FriendFolderError::UnsafePath(
                "the friend folder is a symbolic link",
            ));
        }
        if !metadata.is_dir() {
            return Err(FriendFolderError::UnsafePath(
                "the friend folder is not a directory",
            ));
        }
        let root = fs::canonicalize(folder).map_err(|e| io_at(folder, e))?;
        Ok(Self {
            root,
            friend,
            limits,
        })
    }

    /// The canonical friend folder path.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The friend ID used for storage accounting.
    #[must_use]
    pub fn friend(&self) -> &str {
        &self.friend
    }

    /// The file limits this folder enforces.
    #[must_use]
    pub fn limits(&self) -> FriendFileLimits {
        self.limits
    }

    /// Where staged attachments live while a task runs.
    #[must_use]
    pub fn attachments_dir(&self) -> PathBuf {
        self.root.join(ATTACHMENTS_DIR)
    }

    /// Where the agent writes result files for collection.
    #[must_use]
    pub fn results_dir(&self) -> PathBuf {
        self.root.join(RESULTS_DIR)
    }

    /// Place `incoming` into `<friend folder>/attachments/` and reserve their
    /// storage in `accounting`. Any file type is allowed as opaque bytes.
    ///
    /// All files are validated (size, name, count, task total) before any
    /// write. The task folders are cleared safely first (a link in their place
    /// is unlinked, never followed), then each file is created new, `0600` and
    /// linked only inside the verified attachments folder. If any reservation
    /// or write fails, every file and reservation made by this call is rolled
    /// back.
    ///
    /// # Errors
    ///
    /// [`FriendFolderError::Refused`] for an X12a file/count/size/storage
    /// refusal, [`FriendFolderError::DuplicateName`] for two files with the
    /// same name, [`FriendFolderError::UnsafePath`] or
    /// [`FriendFolderError::Io`] for unsafe/failing placement.
    pub fn stage_attachments(
        &self,
        incoming: &[TaskFile],
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<StagedTask, FriendFolderError> {
        self.stage_attachments_with(incoming, accounting, |path, bytes, name| {
            match write_new_private(path, bytes) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    Err(FriendFolderError::DuplicateName(name.to_owned()))
                }
                Err(error) => Err(io_at(path, error)),
            }
        })
    }

    fn stage_attachments_with(
        &self,
        incoming: &[TaskFile],
        accounting: &mut dyn FriendStorageAccounting,
        mut write_file: impl FnMut(&Path, &[u8], &str) -> Result<(), FriendFolderError>,
    ) -> Result<StagedTask, FriendFolderError> {
        let mut metas = Vec::with_capacity(incoming.len());
        let mut names = BTreeSet::new();
        for input in incoming {
            let size = u64::try_from(input.bytes.len()).unwrap_or(u64::MAX);
            let meta = x12a::check_friend_file_meta(&input.path, size, &self.limits)?;
            if !is_plain_component(&input.path) {
                return Err(FriendFolderError::UnsafePath(
                    "a file name is not one plain path component",
                ));
            }
            if !names.insert(input.path.clone()) {
                return Err(FriendFolderError::DuplicateName(input.path.clone()));
            }
            metas.push(meta);
        }
        x12a::check_friend_task_files(&metas, &self.limits)?;
        let reserved = self.reserve_all(&metas, accounting)?;

        let attachments_dir = self.attachments_dir();
        let results_dir = self.results_dir();
        let placed = (|| -> Result<(), FriendFolderError> {
            remove_task_path(&attachments_dir)?;
            remove_task_path(&results_dir)?;
            create_private_dir(&self.root, &attachments_dir)?;
            create_private_dir(&self.root, &results_dir)?;
            for (input, meta) in incoming.iter().zip(&metas) {
                let dest = checked_child_path(&attachments_dir, &meta.name)?;
                write_file(&dest, &input.bytes, &meta.name)?;
                verify_private_file(&dest)?;
            }
            Ok(())
        })();
        if let Err(error) = placed {
            let _ = remove_task_path(&attachments_dir);
            let _ = remove_task_path(&results_dir);
            release_reserved(&self.friend, &reserved, accounting);
            return Err(error);
        }

        let files = metas
            .into_iter()
            .map(|f| PlacedFile {
                name: f.name,
                media_type: f.media_type,
                size: f.size,
            })
            .collect();
        Ok(StagedTask {
            folder: self.clone(),
            files,
            attachments_dir,
            results_dir,
            released: false,
        })
    }

    fn reserve_all(
        &self,
        metas: &[x12a::FriendFile],
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<Vec<u64>, FriendFolderError> {
        let mut reserved = Vec::with_capacity(metas.len());
        for meta in metas {
            if let Err(refusal) = accounting.reserve(&self.friend, meta.size) {
                release_reserved(&self.friend, &reserved, accounting);
                return Err(refusal.into());
            }
            reserved.push(meta.size);
        }
        Ok(reserved)
    }

    fn checked_task_files(
        &self,
        files: &[TaskFile],
    ) -> Result<Vec<x12a::FriendFile>, FriendFolderError> {
        let mut metas = Vec::with_capacity(files.len());
        let mut names = BTreeSet::new();
        for file in files {
            let size = u64::try_from(file.bytes.len()).unwrap_or(u64::MAX);
            let meta = x12a::check_friend_file_meta(&file.path, size, &self.limits)?;
            if !is_plain_component(&file.path) {
                return Err(FriendFolderError::UnsafePath(
                    "a file name is not one plain path component",
                ));
            }
            if !names.insert(file.path.clone()) {
                return Err(FriendFolderError::DuplicateName(file.path.clone()));
            }
            metas.push(meta);
        }
        x12a::check_friend_task_files(&metas, &self.limits)?;
        Ok(metas)
    }
}

fn release_reserved(friend: &str, reserved: &[u64], accounting: &mut dyn FriendStorageAccounting) {
    for size in reserved.iter().rev() {
        accounting.release(friend, *size);
    }
}

/// A checked file placed in the friend folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedFile {
    /// The validated display name.
    pub name: String,
    /// Advisory media type from the name; never an execution choice.
    pub media_type: &'static str,
    /// Plaintext size, bytes.
    pub size: u64,
}

/// A task's attachments staged in its friend folder, with the accounting
/// reservations still held until [`StagedTask::cleanup`].
#[derive(Debug)]
pub struct StagedTask {
    folder: FriendFolder,
    files: Vec<PlacedFile>,
    attachments_dir: PathBuf,
    results_dir: PathBuf,
    released: bool,
}

impl StagedTask {
    /// The friend folder and limits this task belongs to.
    #[must_use]
    pub fn folder(&self) -> &FriendFolder {
        &self.folder
    }

    /// The placed attachment metadata, in input order.
    #[must_use]
    pub fn files(&self) -> &[PlacedFile] {
        &self.files
    }

    /// The folder holding the task's placed attachments.
    #[must_use]
    pub fn attachments_dir(&self) -> &Path {
        &self.attachments_dir
    }

    /// The folder from which the task's results are collected.
    #[must_use]
    pub fn results_dir(&self) -> &Path {
        &self.results_dir
    }

    /// Collect the result files from `<friend folder>/results/` back out.
    /// Only top-level regular files with X12a-valid names are collected; a
    /// symbolic link, hard link, directory or special entry refuses the
    /// collection and nothing from it is returned. The X12a per-file, count
    /// and total limits and the storage accounting room are checked before
    /// any file is read or removed. On success the files are unlinked (never
    /// following a link) and their temporary accounting is released.
    ///
    /// # Errors
    ///
    /// [`FriendFolderError::Refused`] for an X12a rule or storage refusal,
    /// [`FriendFolderError::UnsafePath`] for a link/unsafe entry, or
    /// [`FriendFolderError::Io`] for a failed read or removal.
    pub fn collect_results(
        &mut self,
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<Vec<TaskFile>, FriendFolderError> {
        self.folder
            .collect_results_from(&self.results_dir, accounting)
    }

    /// Remove the task's attachments and results folders safely and release
    /// the staged attachments' accounting. Idempotent for accounting; a
    /// second call releases nothing again. Never follows a link in place of
    /// either folder (it unlinks the link only).
    ///
    /// # Errors
    ///
    /// [`FriendFolderError::Io`] or [`FriendFolderError::UnsafePath`] if a
    /// task folder could not be removed; the accounting is still released.
    pub fn cleanup(
        &mut self,
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<(), FriendFolderError> {
        let mut first_error = None;
        for path in [&self.attachments_dir, &self.results_dir] {
            if let Err(error) = remove_task_path(path)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        if !self.released {
            for file in self.files.iter().rev() {
                accounting.release(&self.folder.friend, file.size);
            }
            self.released = true;
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl FriendFolder {
    #[allow(clippy::too_many_lines)] // list, check, read, reserve, remove: one ordered collection pass
    fn collect_results_from(
        &self,
        results_dir: &Path,
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<Vec<TaskFile>, FriendFolderError> {
        match fs::symlink_metadata(results_dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_at(results_dir, error)),
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(FriendFolderError::UnsafePath(
                        "the results path is not a real directory",
                    ));
                }
            }
        }
        // The canonical check and the read below are separate operations; a
        // concurrent swap of `results_dir` is bounded by the box being the
        // primary boundary. Each file is re-checked after opening, and on
        // Unix it is opened with O_NOFOLLOW; other platforms check with lstat
        // before a normal open.
        let canonical = fs::canonicalize(results_dir).map_err(|e| io_at(results_dir, e))?;
        if canonical != results_dir || !canonical.starts_with(&self.root) {
            return Err(FriendFolderError::UnsafePath(
                "the results path leaves the friend folder",
            ));
        }

        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        let reader = fs::read_dir(results_dir).map_err(|e| io_at(results_dir, e))?;
        for entry in reader {
            let entry = entry.map_err(|e| io_at(results_dir, e))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return Err(FriendFolderError::Refused(FriendFileRefusal::Name));
            };
            entries.push((name.clone(), checked_child_path(results_dir, &name)?));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut checked = Vec::with_capacity(entries.len());
        for (name, path) in &entries {
            let metadata = fs::symlink_metadata(path).map_err(|e| io_at(path, e))?;
            if metadata.file_type().is_symlink() {
                return Err(FriendFolderError::UnsafePath(
                    "a result file is a symbolic link",
                ));
            }
            if !metadata.is_file() {
                return Err(FriendFolderError::UnsafePath(
                    "a result entry is not a regular file",
                ));
            }
            checked.push(x12a::check_friend_file_meta(
                name,
                metadata.len(),
                &self.limits,
            )?);
        }
        x12a::check_friend_task_files(&checked, &self.limits)?;

        let mut ordered = Vec::with_capacity(entries.len());
        let mut actual_metas = Vec::with_capacity(entries.len());
        let mut running_total = 0u64;
        for (name, path) in &entries {
            let bytes = read_regular_bounded(path, self.limits.max_file_bytes)?;
            let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            let actual = x12a::check_friend_file_meta(name, size, &self.limits)?;
            running_total = running_total.saturating_add(actual.size);
            if running_total > self.limits.max_task_bytes {
                return Err(FriendFolderError::Refused(FriendFileRefusal::TotalTooLarge));
            }
            actual_metas.push(actual.clone());
            ordered.push((path.clone(), TaskFile::new(actual.name, bytes)));
        }
        x12a::check_friend_task_files(&actual_metas, &self.limits)?;
        let reserved = self.reserve_all(&actual_metas, accounting)?;

        let mut remove_error = None;
        for (path, _) in &ordered {
            if let Err(error) = remove_result_file(path)
                && remove_error.is_none()
            {
                remove_error = Some(error);
            }
        }
        release_reserved(&self.friend, &reserved, accounting);
        if let Some(error) = remove_error {
            return Err(error);
        }
        Ok(ordered.into_iter().map(|(_, file)| file).collect())
    }

    /// Validate result files returned by a [`TaskRunner`] with the X12a rules
    /// and storage accounting, rejecting duplicates.
    fn validate_result_files(
        &self,
        files: Vec<TaskFile>,
        accounting: &mut dyn FriendStorageAccounting,
    ) -> Result<Vec<TaskFile>, FriendFolderError> {
        let metas = self.checked_task_files(&files)?;
        let reserved = self.reserve_all(&metas, accounting)?;
        release_reserved(&self.friend, &reserved, accounting);
        let mut files = files;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }
}

/// Why [`run_with_task_runner`] did not complete, or completed with a cleanup
/// failure. Cleanup is attempted on every failed path.
#[derive(Debug)]
pub enum RunFilesError {
    /// Staging the incoming attachments failed; nothing was left behind.
    Files(FriendFolderError),
    /// The task run failed or was cancelled; `cleanup` is set when cleanup
    /// also failed.
    Task {
        /// The task runner's error (for cancellation, its cancelled error).
        task: BoxError,
        /// A cleanup failure, if any.
        cleanup: Option<FriendFolderError>,
    },
    /// Collecting result files failed; `cleanup` is set when cleanup also
    /// failed.
    Collect {
        /// The collection error.
        collect: FriendFolderError,
        /// A cleanup failure, if any.
        cleanup: Option<FriendFolderError>,
    },
    /// The task succeeded and results were collected, but cleanup failed.
    Cleanup(FriendFolderError),
}

impl fmt::Display for RunFilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Files(error) => write!(f, "staging friend files: {error}"),
            Self::Task { task, cleanup } => match cleanup {
                Some(cleanup) => write!(f, "task failed ({task}) and cleanup failed ({cleanup})"),
                None => write!(f, "task failed: {task}"),
            },
            Self::Collect { collect, cleanup } => match cleanup {
                Some(cleanup) => write!(
                    f,
                    "collecting result files failed ({collect}) and cleanup failed ({cleanup})"
                ),
                None => write!(f, "collecting result files failed: {collect}"),
            },
            Self::Cleanup(error) => write!(f, "cleaning up friend files: {error}"),
        }
    }
}

impl std::error::Error for RunFilesError {}

/// Integration seam for X5's task run: stage `files` in `folder`, call X0's
/// [`TaskRunner::run`] with `text` and `files`, collect result files from the
/// friend folder's `results/` folder plus any files the runner returns in its
/// [`TaskResult`] (all checked by the X12a rules), and clean up the task
/// folders and accounting on every path (success, failure or cancellation).
/// A runner `Err(BoxError)` is returned unchanged with any cleanup failure.
///
/// # Errors
///
/// [`RunFilesError`] for a staging, collection or cleanup refusal, or the
/// task runner's [`BoxError`].
pub async fn run_with_task_runner(
    folder: &FriendFolder,
    text: &str,
    files: &[TaskFile],
    accounting: &mut dyn FriendStorageAccounting,
    runner: &dyn TaskRunner,
) -> Result<TaskResult, RunFilesError> {
    let mut staged = folder
        .stage_attachments(files, accounting)
        .map_err(RunFilesError::Files)?;
    let result = match runner.run(text, files).await {
        Ok(result) => result,
        Err(error) => {
            let cleanup = staged.cleanup(accounting).err();
            return Err(RunFilesError::Task {
                task: error,
                cleanup,
            });
        }
    };
    let folder_files = match staged.collect_results(accounting) {
        Ok(files) => files,
        Err(collect) => {
            let cleanup = staged.cleanup(accounting).err();
            return Err(RunFilesError::Collect { collect, cleanup });
        }
    };
    let mut all_files = folder_files;
    all_files.extend(result.files);
    let files = match folder.validate_result_files(all_files, accounting) {
        Ok(files) => files,
        Err(collect) => {
            let cleanup = staged.cleanup(accounting).err();
            return Err(RunFilesError::Collect { collect, cleanup });
        }
    };
    if let Err(cleanup) = staged.cleanup(accounting) {
        return Err(RunFilesError::Cleanup(cleanup));
    }
    Ok(TaskResult {
        answer: result.answer,
        files,
        record: result.record,
    })
}

/// Create a directory below the already-canonical `root` without following a
/// link, and prove it is the real path `root/<name>`.
fn create_private_dir(root: &Path, path: &Path) -> Result<(), FriendFolderError> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(FriendFolderError::UnsafePath(
                "a task folder entry already exists",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_at(path, error)),
    }
    create_dir_mode(path).map_err(|e| io_at(path, e))?;
    let metadata = fs::symlink_metadata(path).map_err(|e| io_at(path, e))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(FriendFolderError::UnsafePath(
            "the task folder is not a real directory",
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|e| io_at(path, e))?;
    if canonical != path || !canonical.starts_with(root) {
        return Err(FriendFolderError::UnsafePath(
            "the task folder leaves the friend folder",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn create_dir_mode(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_dir_mode(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Create a new private (`0600`, never executable) file without following a
/// link; remove it again if anything fails after its creation.
fn write_new_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let written = (|| -> io::Result<()> {
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.flush()
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    #[cfg(unix)]
    if let Err(error) = set_file_mode_private(path) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(unix)]
fn set_file_mode_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

fn verify_private_file(path: &Path) -> Result<(), FriendFolderError> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_at(path, e))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(FriendFolderError::UnsafePath(
            "a placed file is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o111 != 0 {
            return Err(FriendFolderError::UnsafePath("a placed file is executable"));
        }
    }
    Ok(())
}

/// Read a regular file inside the friend folder, refusing a link before
/// opening and re-checking the opened file, capped at `max_bytes`; Unix also
/// opens with `O_NOFOLLOW` and refuses a hard-linked file.
fn read_regular_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, FriendFolderError> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_at(path, e))?;
    if metadata.file_type().is_symlink() {
        return Err(FriendFolderError::UnsafePath(
            "a result file is a symbolic link",
        ));
    }
    if !metadata.is_file() {
        return Err(FriendFolderError::UnsafePath(
            "a result entry is not a regular file",
        ));
    }
    check_result_metadata(&metadata)?;
    if metadata.len() > max_bytes {
        return Err(FriendFolderError::Refused(FriendFileRefusal::TooLarge));
    }

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|e| io_at(path, e))?;
    let opened = file.metadata().map_err(|e| io_at(path, e))?;
    if !opened.is_file() {
        return Err(FriendFolderError::UnsafePath(
            "a result entry is not a regular file",
        ));
    }
    check_result_metadata(&opened)?;
    if opened.len() > max_bytes {
        return Err(FriendFolderError::Refused(FriendFileRefusal::TooLarge));
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| io_at(path, e))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(FriendFolderError::Refused(FriendFileRefusal::TooLarge));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn check_result_metadata(metadata: &fs::Metadata) -> Result<(), FriendFolderError> {
    use std::os::unix::fs::MetadataExt as _;
    if metadata.nlink() != 1 {
        return Err(FriendFolderError::UnsafePath(
            "a result file has more than one link",
        ));
    }
    Ok(())
}

/// Hard-link refusal is Unix-only; other platforms have no equivalent check.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // keeps the Unix check's signature
fn check_result_metadata(_metadata: &fs::Metadata) -> Result<(), FriendFolderError> {
    Ok(())
}

/// Unlink the collected result file at `path`; never follow a link or remove
/// a real directory.
fn remove_result_file(path: &Path) -> Result<(), FriendFolderError> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_at(path, error)),
        Ok(metadata) => metadata,
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        return Err(FriendFolderError::UnsafePath(
            "a result entry is not a regular file",
        ));
    }
    unlink_entry(path).map_err(|e| io_at(path, e))
}

/// Remove `path` and anything below it without following a symbolic link. A
/// link at `path` itself is unlinked, never traversed.
fn remove_task_path(path: &Path) -> Result<(), FriendFolderError> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_at(path, error)),
        Ok(metadata) => metadata,
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        remove_dir_contents(path)?;
        match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_at(path, error)),
        }
    } else {
        unlink_entry(path).map_err(|e| io_at(path, e))
    }
}

fn remove_dir_contents(dir: &Path) -> Result<(), FriendFolderError> {
    let reader = fs::read_dir(dir).map_err(|e| io_at(dir, e))?;
    for entry in reader {
        let entry = entry.map_err(|e| io_at(dir, e))?;
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_at(&path, error)),
            Ok(metadata) => metadata,
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            remove_dir_contents(&path)?;
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_at(&path, error)),
            }
        } else {
            unlink_entry(&path).map_err(|e| io_at(&path, e))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn unlink_entry(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(not(unix))]
fn unlink_entry(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|_| fs::remove_dir(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_limits() -> FriendFileLimits {
        FriendFileLimits {
            max_file_bytes: 32,
            max_files_per_task: 3,
            max_task_bytes: 48,
            per_friend_bytes: 64,
            per_friend_files: 8,
            total_bytes: 128,
            total_files: 16,
        }
    }

    #[test]
    fn a_write_failure_rolls_back_placed_files_and_reservations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder =
            FriendFolder::open(dir.path(), "friend-a", small_limits()).expect("friend folder");
        let mut accounting = MemoryFriendStorage::new(small_limits());
        let incoming = [
            TaskFile::new("first.bin", vec![1, 2, 3]),
            TaskFile::new("second.bin", vec![4, 5, 6]),
        ];
        let mut calls = 0u8;
        let result = folder.stage_attachments_with(&incoming, &mut accounting, |path, bytes, _| {
            calls += 1;
            if calls == 2 {
                return Err(io_at(path, io::Error::other("planted write failure")));
            }
            write_new_private(path, bytes).map_err(|e| io_at(path, e))
        });
        assert!(result.is_err());
        assert_eq!(accounting.totals(), (0, 0));
        assert!(!folder.attachments_dir().exists());
        assert!(!folder.results_dir().exists());
    }
}
