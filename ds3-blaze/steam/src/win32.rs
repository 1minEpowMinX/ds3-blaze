//! Shared Win32 helpers for dynamic library loading and paths beside the executable.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

/// Returns the path of `file` beside the running executable, or a relative path
/// if the executable's path cannot be read.
pub fn beside_exe(file: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(file)))
        .unwrap_or_else(|| PathBuf::from(file))
}

/// Encodes `s` as a NUL-terminated UTF-16 vector for Windows `*W` APIs.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Resolves a single exported function symbol from `module`.
///
/// # Safety
///
/// `module` must be a valid loaded DLL handle, `name` must be NUL-terminated,
/// and `T` must match the exact ABI and signature of the exported symbol.
pub(crate) unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> io::Result<T> {
    // SAFETY: caller guarantees `module` is valid and `name` is NUL-terminated.
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    match ptr {
        // SAFETY: caller guarantees `T` is a function pointer matching the export.
        Some(f) => Ok(unsafe { std::mem::transmute_copy(&f) }),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing export {}",
                String::from_utf8_lossy(name).trim_end_matches('\0')
            ),
        )),
    }
}

/// Resolves the first available symbol from `names` in `module`.
///
/// # Safety
///
/// Same requirements as [`load_sym`] for every candidate in `names`.
pub(crate) unsafe fn load_any_sym<T>(module: HMODULE, names: &[&[u8]]) -> io::Result<T> {
    for name in names {
        // SAFETY: forwarded from caller.
        if let Ok(sym) = unsafe { load_sym(module, name) } {
            return Ok(sym);
        }
    }
    let joined = names
        .iter()
        .map(|n| {
            String::from_utf8_lossy(n)
                .trim_end_matches('\0')
                .to_string()
        })
        .collect::<Vec<_>>()
        .join(" / ");
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("missing export ({joined})"),
    ))
}
