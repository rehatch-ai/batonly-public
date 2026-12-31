//! Small filesystem helpers that refuse links and keep private modes.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Create or check a directory that must not be a symbolic link.
pub(crate) fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "refusing symbolic link where a directory is required: {}",
                    path.display()
                )));
            }
            if !meta.is_dir() {
                return Err(invalid(format!("not a directory: {}", path.display())));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path)?;
        }
        Err(e) => return Err(e),
    }
    set_dir_mode(path)
}

pub(crate) fn set_dir_mode(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path)?;
    }
    Ok(())
}

pub(crate) fn set_file_mode_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path)?;
    }
    Ok(())
}

/// Refuse an existing symbolic link at `path`.
pub(crate) fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(invalid(format!(
            "refusing symbolic link: {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Write a file owned by this user only, via a temporary file in the same
/// directory and a rename, so a reader never sees a partial credential.
pub(crate) fn atomic_write_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid(format!("path has no parent: {}", path.display())))?;
    fs::create_dir_all(parent)?;
    reject_symlink(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("invalid file name: {}", path.display())))?;
    let mut last_error = None;
    for _ in 0..8 {
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp: PathBuf = parent.join(format!(".{name}.{}.{nonce}.tmp", std::process::id()));
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_error = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_data()?;
            set_file_mode_private(&temp)?;
            Ok(())
        })();
        drop(file);
        if let Err(e) = result {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        match fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&temp);
                return Err(e);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("could not allocate a temporary file")))
}

/// Remove a file if it exists (a missing file is not an error).
pub(crate) fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
