//! Sharing root and per agent/friend folder layout.
//!
//! The root is kept disjoint from every real settings or sign-in path the
//! provider names. Each folder has four siblings: `home` (the isolated
//! settings home handed to the box), `signin` (the sharing-only sign-in folder
//! that holds the provider's sign-in files and is never a real settings
//! folder), `work` (an empty scratch folder for the sign-in box) and
//! `control` (Batonly's state, lock and lease; never handed to the box).

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::SignInError;
use crate::fs_util;
use crate::provider::SignInProvider;

/// The root under which sharing-only sign-in folders live.
#[derive(Clone, Debug)]
pub struct SharingSignInHome {
    root: PathBuf,
}

impl SharingSignInHome {
    /// Validates the sharing root path without touching the filesystem.
    ///
    /// An existing root must be a real folder, not a symbolic link, and must
    /// not be a filesystem root. A missing root is resolved through its
    /// deepest existing ancestor and created owner-only later, after it has
    /// been checked against the provider's real settings paths.
    ///
    /// # Errors
    /// Returns [`SignInError::Invalid`] for a refused root and
    /// [`SignInError::Io`] if an existing path cannot be inspected.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, SignInError> {
        let raw = root.into();
        if raw.as_os_str().is_empty() {
            return Err(SignInError::Invalid("sharing root is empty".into()));
        }
        let root = match fs::symlink_metadata(&raw) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SignInError::Invalid(
                        "sharing root must not be a symbolic link".into(),
                    ));
                }
                if !meta.is_dir() {
                    return Err(SignInError::Invalid(
                        "sharing root is not a directory".into(),
                    ));
                }
                fs::canonicalize(&raw)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => resolve_for_compare(&raw)?,
            Err(e) => return Err(e.into()),
        };
        if root.parent().is_none() {
            return Err(SignInError::Invalid(
                "sharing root must not be a filesystem root".into(),
            ));
        }
        Ok(Self { root })
    }

    /// The canonical sharing root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Computes the folder for one provider and friend after checking that it
    /// is disjoint from every real settings path the provider names.
    #[must_use = "the folder is validated only when this function is called"]
    ///
    /// # Errors
    /// Returns [`SignInError::Invalid`] for an unsafe id or when the sharing
    /// root or folder overlaps a real settings or sign-in path.
    pub fn folder(
        &self,
        provider: &dyn SignInProvider,
        friend_id: &str,
    ) -> Result<SharingFolder, SignInError> {
        let profile = provider.profile_id();
        validate_component(profile, "provider profile")?;
        validate_component(friend_id, "friend id")?;
        let container = self.root.join(profile).join(friend_id);
        let home = container.join("home");
        let signin = container.join("signin");
        let control = container.join("control");
        let work = container.join("work");
        for real in provider.real_settings_paths() {
            if real.as_os_str().is_empty() {
                return Err(SignInError::Invalid("a real settings path is empty".into()));
            }
            let real = resolve_for_compare(&real)?;
            for candidate in [&self.root, &container, &home, &signin, &control, &work] {
                if overlaps(candidate, &real) {
                    return Err(SignInError::Invalid(
                        "sharing sign-in folder overlaps a real settings or sign-in path".into(),
                    ));
                }
            }
        }
        Ok(SharingFolder {
            root: self.root.clone(),
            container,
            home,
            signin,
            control,
            work,
            profile: profile.to_owned(),
            friend_id: friend_id.to_owned(),
            agent: provider.agent(),
        })
    }
}

/// One agent/friend sharing folder.
#[derive(Clone, Debug)]
pub struct SharingFolder {
    root: PathBuf,
    container: PathBuf,
    home: PathBuf,
    signin: PathBuf,
    control: PathBuf,
    work: PathBuf,
    profile: String,
    friend_id: String,
    agent: String,
}

impl SharingFolder {
    /// The isolated settings home handed to the box.
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The sharing-only sign-in folder handed to the sign-in box. It holds
    /// only provider sign-in state, never real settings, and is kept for
    /// refresh and later friend boxes.
    #[must_use]
    pub fn signin(&self) -> &Path {
        &self.signin
    }

    /// Batonly's control folder (state, lock and lease); never given to a box.
    #[must_use]
    pub fn control(&self) -> &Path {
        &self.control
    }

    /// The empty scratch folder given to a sign-in box.
    #[must_use]
    pub fn work(&self) -> &Path {
        &self.work
    }

    /// The folder holding `home`, `signin`, `control` and `work`.
    #[must_use]
    pub fn container(&self) -> &Path {
        &self.container
    }

    /// The provider profile id.
    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// The friend id.
    #[must_use]
    pub fn friend_id(&self) -> &str {
        &self.friend_id
    }

    /// The agent this folder belongs to.
    #[must_use]
    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub(crate) fn state_path(&self) -> PathBuf {
        self.control.join("state.json")
    }

    pub(crate) fn lock_path(&self) -> PathBuf {
        self.control.join("refresh.lock")
    }

    /// Creates the folder and its siblings, refusing symbolic links.
    pub(crate) fn ensure_dirs(&self) -> Result<(), SignInError> {
        match fs::symlink_metadata(&self.root) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(SignInError::Invalid(
                        "sharing root is not a plain directory".into(),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.root)?;
                let meta = fs::symlink_metadata(&self.root)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(SignInError::Invalid(
                        "sharing root is not a plain directory".into(),
                    ));
                }
            }
            Err(e) => return Err(e.into()),
        }
        fs_util::tighten_dir(&self.root)?;
        let profile_dir = self.root.join(&self.profile);
        ensure_private_dir(&profile_dir)?;
        ensure_private_dir(&self.container)?;
        ensure_private_dir(&self.home)?;
        ensure_private_dir(&self.signin)?;
        ensure_private_dir(&self.control)?;
        ensure_private_dir(&self.work)?;
        Ok(())
    }
}

pub(crate) fn validate_component(value: &str, what: &str) -> Result<(), SignInError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(SignInError::Invalid(format!(
            "{what} is not a safe folder name"
        )));
    }
    Ok(())
}

/// Ensures `path` is a real, owner-only folder. Refuses a symbolic link or a
/// non-folder already at that path.
pub(crate) fn ensure_private_dir(path: &Path) -> Result<(), SignInError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SignInError::Invalid(
                    "sharing folder path is not a plain directory".into(),
                ));
            }
            fs_util::tighten_dir(path)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match create_private_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SignInError::Invalid(
                    "sharing folder path is not a plain directory".into(),
                ));
            }
            fs_util::tighten_dir(path)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn absolute_lexical(path: &Path) -> std::io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// Resolves a path for overlap checks: canonicalizes its deepest existing
/// ancestor so aliases through symbolic links are seen, then appends the
/// remaining components.
fn resolve_for_compare(path: &Path) -> std::io::Result<PathBuf> {
    let abs = absolute_lexical(path)?;
    let mut existing = abs.clone();
    let mut tail = PathBuf::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(_) => {
                let canon = fs::canonicalize(&existing)?;
                if tail.as_os_str().is_empty() {
                    return Ok(canon);
                }
                let mut joined = canon;
                joined.push(tail);
                return Ok(joined);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name() else {
                    return Ok(abs);
                };
                let mut next_tail = PathBuf::from(name);
                next_tail.push(tail);
                tail = next_tail;
                if !existing.pop() {
                    return Ok(abs);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_folder_names_are_refused() {
        for name in ["", ".", "..", "a/b", "a\\b", "a b", "a:b"] {
            assert!(validate_component(name, "friend id").is_err(), "{name:?}");
        }
        assert!(validate_component("friend-1_A", "friend id").is_ok());
    }

    #[test]
    fn path_overlap_is_component_wise() {
        assert!(overlaps(Path::new("/a/b"), Path::new("/a")));
        assert!(overlaps(Path::new("/a"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a/b"), Path::new("/a/b")));
        assert!(!overlaps(Path::new("/a/b"), Path::new("/a/bc")));
    }
}
