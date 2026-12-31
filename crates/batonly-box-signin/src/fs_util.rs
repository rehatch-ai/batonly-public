//! Small file helpers with private permissions and no symlink following.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn apply_private_mode(opts: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = opts;
}

fn apply_no_follow(opts: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    #[cfg(not(unix))]
    let _ = opts;
}

#[cfg(not(unix))]
fn reject_symlink(path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing a symbolic link",
            ));
        }
    }
    Ok(())
}

/// Opens an existing private file for reading without following a symlink.
pub(crate) fn open_private_read(path: &Path) -> io::Result<File> {
    #[cfg(not(unix))]
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    apply_no_follow(&mut opts);
    opts.open(path)
}

/// Opens or creates a private read-write file without following a symlink.
pub(crate) fn open_private_rw(path: &Path) -> io::Result<File> {
    #[cfg(not(unix))]
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    apply_private_mode(&mut opts);
    apply_no_follow(&mut opts);
    let file = opts.open(path)?;
    set_private_file_mode(&file)?;
    Ok(file)
}

/// Creates a new private file; fails if it already exists.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    #[cfg(not(unix))]
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    apply_private_mode(&mut opts);
    apply_no_follow(&mut opts);
    let file = opts.open(path)?;
    set_private_file_mode(&file)?;
    Ok(file)
}

#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn set_private_file_mode(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(())
    }
}

/// Reads a private file, refusing anything larger than `limit`.
pub(crate) fn read_private_to_string(path: &Path, limit: u64) -> io::Result<String> {
    let file = open_private_read(path)?;
    let len = file.metadata()?.len();
    if len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file is larger than the allowed limit",
        ));
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file is larger than the allowed limit",
        ));
    }
    Ok(text)
}

/// Writes `bytes` to a temporary private file in the same folder and renames
/// it into place.
pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "target has no parent folder")
    })?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-{}-{seq}", std::process::id()));
    let result = (|| -> io::Result<()> {
        let mut file = create_private_file(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        sync_parent_dir(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) -> io::Result<()> {
    let dir = File::open(parent)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        // Some Unix filesystems do not support fsync on a directory.
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
        Err(e) => Err(e),
    }
}

/// Removes a file if it exists, without following a symlink.
pub(crate) fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn make_owner_writable(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn remove_file_retry(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_owner_writable(path, 0o600)?;
            fs::remove_file(path)
        }
        Err(e) => Err(e),
    }
}

/// Removes a file or folder tree without following symlinks. A symlink at
/// `path` or inside it is removed as a link; its target is never touched.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return remove_file_retry(path);
    }
    let read = match fs::read_dir(path) {
        Ok(read) => read,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_owner_writable(path, 0o700)?;
            fs::read_dir(path)?
        }
        Err(e) => return Err(e),
    };
    for entry in read {
        let entry = entry?;
        remove_tree(&entry.path())?;
    }
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_owner_writable(path, 0o700)?;
            fs::remove_dir(path)
        }
        Err(e) => Err(e),
    }
}

/// Sets an owner-only folder mode on Unix.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
pub(crate) fn tighten_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
