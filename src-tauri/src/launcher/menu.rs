//! "Open with..." and Explorer properties for launcher rows.
//! Vendored from Heimdall (`crates/heimdall/src/menu.rs`, MIT).

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::UI::Shell::*;

/// "Open with..." for a file.
pub fn open_with(path: &str) {
    let file = HSTRING::from(path);
    let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC };
    unsafe { SHOpenWithDialog(None, &info).ok() };
}

/// The Explorer properties dialog for a file or folder.
pub fn properties(path: &str) {
    unsafe { SHObjectProperties(None, SHOP_FILEPATH, &HSTRING::from(path), PCWSTR::null()).ok().ok() };
}
