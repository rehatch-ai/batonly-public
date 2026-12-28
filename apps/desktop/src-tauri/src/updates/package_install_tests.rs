use tauri_plugin_updater::Error;

use super::super::{DOWNLOAD_URL, UpdateError};
use super::{PACKAGE_INSTALL_REFUSED, install_error};

fn text(e: UpdateError) -> String {
    match e {
        UpdateError::Other(text) => text,
        other => panic!("not a plain message: {other:?}"),
    }
}

#[test]
fn a_refused_package_install_gets_the_hint_with_the_download_address() {
    let shown = text(install_error(&Error::PackageInstallFailed));
    assert_eq!(
        shown,
        PACKAGE_INSTALL_REFUSED.replace("{URL}", DOWNLOAD_URL)
    );
    assert!(shown.contains(DOWNLOAD_URL), "{shown}");
    assert!(!shown.contains("{URL}"), "{shown}");
}

#[test]
fn other_install_errors_keep_their_own_words_and_get_no_hint() {
    let hint = PACKAGE_INSTALL_REFUSED.replace("{URL}", DOWNLOAD_URL);
    for e in [
        Error::DebInstallFailed,
        Error::AuthenticationFailed,
        Error::InvalidUpdaterFormat,
        Error::TempDirNotFound,
        Error::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
    ] {
        let shown = text(install_error(&e));
        assert_eq!(shown, format!("Couldn't install the update: {e}"));
        assert!(
            !shown.contains("not allowed to install packages"),
            "{shown}"
        );
        assert_ne!(shown, hint);
    }
}
