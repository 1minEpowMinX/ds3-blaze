//! Conversions the window's Win32 calls share.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// Returns `text` as a NUL-terminated UTF-16 string.
pub fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}
