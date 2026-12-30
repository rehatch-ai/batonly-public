//! Saving a friend's piece where the person chooses (#46): the system save
//! dialog runs here in Rust, and only the chosen path is written. The web
//! view sends the piece's text and a suggested file name; it never names a
//! path. Cancelling returns `false` and says nothing; a failed write returns
//! `save_failed` for the page's own words. Navigation stays untouched.

use std::io;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::billing::IpcError;

const DEFAULT_NAME: &str = "piece.txt";
const NAME_MAX: usize = 120;

/// A plain suggested file name: no folder separators, no control or reserved
/// path characters, trimmed, and never empty. The dialog's chosen path is what
/// is written, not this name.
pub(crate) fn safe_file_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        let clean = if ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            ' '
        } else {
            ch
        };
        if out.chars().count() >= NAME_MAX {
            break;
        }
        out.push(clean);
    }
    let trimmed = out.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        DEFAULT_NAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn write_piece(path: &Path, text: &str) -> io::Result<()> {
    std::fs::write(path, text.as_bytes())
}

/// Write to `chosen`, or nothing when the dialog was cancelled. A write
/// failure is `save_failed` (the page says it could not be saved).
pub(crate) fn save_to_chosen(chosen: Option<PathBuf>, text: &str) -> Result<bool, IpcError> {
    let Some(path) = chosen else { return Ok(false) };
    write_piece(&path, text).map_err(|_| IpcError::new("save_failed"))?;
    Ok(true)
}

/// Save the piece `text` under the file name the person chooses.
#[tauri::command]
pub async fn save_piece(app: AppHandle, name: String, text: String) -> Result<bool, IpcError> {
    let hold =
        crate::confirm::hold_dialog().ok_or_else(|| IpcError::new(crate::confirm::DIALOG_OPEN))?;
    let (answer, mut answered) = tauri::async_runtime::channel::<Option<PathBuf>>(1);
    let mut dialog = app.dialog().file().set_file_name(safe_file_name(&name));
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file(move |chosen| {
        drop(hold);
        let _ = answer.try_send(chosen.and_then(|f| f.into_path().ok()));
    });
    let chosen = answered.recv().await.flatten();
    save_to_chosen(chosen, &text)
}

#[cfg(test)]
#[path = "save_piece_tests.rs"]
mod tests;
