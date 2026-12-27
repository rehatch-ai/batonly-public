//! The words for a Linux package install that the package manager refused.
//!
//! The updater plugin reports that failure as
//! [`tauri_plugin_updater::Error::PackageInstallFailed`] ("Failed to
//! install package"): the `.deb` or `.rpm` was handed to the package
//! manager through pkexec, a password dialog or sudo, and none of them
//! installed it. Only that error gets the hint; every other error keeps
//! the words [`super::install_failed`] gives it.

use super::{DOWNLOAD_URL, UpdateError};

/// The message for that failure. `{URL}` is [`DOWNLOAD_URL`].
pub(super) const PACKAGE_INSTALL_REFUSED: &str = "The update was not installed. Batonly could not install the package, most likely because this account is not allowed to install packages on this computer. This version of Batonly keeps working. To update, ask an administrator to install the new .deb from {URL}, or download the AppImage from the same page and run it; the AppImage needs no administrator.";

/// `PACKAGE_INSTALL_REFUSED` as shown, with the download address in.
fn package_install_refused_text() -> String {
    PACKAGE_INSTALL_REFUSED.replace("{URL}", DOWNLOAD_URL)
}

/// The failure of an install by the plugin, in words: the hint for a
/// refused package install, the usual words for anything else.
pub(super) fn install_error(e: &tauri_plugin_updater::Error) -> UpdateError {
    match e {
        tauri_plugin_updater::Error::PackageInstallFailed => {
            UpdateError::Other(package_install_refused_text())
        }
        other => super::install_failed(other),
    }
}

#[cfg(test)]
#[path = "package_install_tests.rs"]
mod tests;
