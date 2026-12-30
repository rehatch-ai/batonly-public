//! Copying text to the system clipboard for the app's own windows.
//!
//! The web view's `navigator.clipboard.writeText` can be refused on macOS (no
//! secure context, or a copy after the click's user activation has gone), so
//! macOS writes through `NSPasteboard` in Rust. Windows and Linux keep the web
//! clipboard in `src/lib/clipboard.ts`; this command returns `copy_failed`
//! there if a screen falls back to it.
//!
//! The command takes the text from one of the app's own windows (`main` or
//! `sharing`; `decide` is refused), writes it once, and returns only success
//! or `copy_failed`. It never reads the clipboard, logs the text or keeps it.

use tauri::{Runtime, Webview};

use crate::billing::IpcError;
use crate::windows::{self, Window};

/// Writes `text` to the system clipboard. `main` and `sharing` only.
///
/// # Errors
///
/// `wrong_window`, or `copy_failed` when the system pasteboard refuses it.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn copy_text<R: Runtime>(webview: Webview<R>, text: String) -> Result<(), IpcError> {
    windows::require_one_of(&webview, &[Window::Main, Window::Sharing])?;
    if !native_copy(&text) {
        return Err(IpcError::new("copy_failed"));
    }
    Ok(())
}

/// Writes `text` to the system pasteboard, replacing what was there. Returns
/// whether the pasteboard accepted it. Reads nothing and logs nothing.
#[cfg(target_os = "macos")]
fn native_copy(text: &str) -> bool {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;

    let pasteboard = NSPasteboard::generalPasteboard();
    // `NSPasteboardTypeString`: the public.utf8-plain-text pasteboard type.
    let text_type = NSString::from_str("public.utf8-plain-text");
    let text = NSString::from_str(text);
    let _ = pasteboard.clearContents();
    pasteboard.setString_forType(&text, &text_type)
}

/// No native clipboard writer outside macOS: Windows and Linux use the web
/// clipboard (`src/lib/clipboard.ts`).
#[cfg(not(target_os = "macos"))]
const fn native_copy(_text: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::native_copy;

    #[test]
    fn the_source_never_logs_or_keeps_the_text() {
        let src = include_str!("clipboard.rs");
        let production = src.split("#[cfg(test)]").next().unwrap_or(src);
        for forbidden in [
            "elog!",
            "println!",
            "eprintln!",
            "dbg!",
            "log::",
            "static ",
            "thread_local!",
        ] {
            assert!(!production.contains(forbidden), "{forbidden}");
        }
        assert!(
            !production.contains("stringForType"),
            "the command never reads the clipboard"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn native_copy_is_unavailable_outside_macos() {
        assert!(!native_copy("never copied"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_copy_writes_to_the_mac_pasteboard() {
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::NSString;
        let unique = format!("batonly-copy-test-{}", std::process::id());
        assert!(native_copy(&unique));
        let pasteboard = NSPasteboard::generalPasteboard();
        let text_type = NSString::from_str("public.utf8-plain-text");
        let got = pasteboard.stringForType(&text_type).map(|s| s.to_string());
        assert_eq!(got.as_deref(), Some(unique.as_str()));
    }
}
