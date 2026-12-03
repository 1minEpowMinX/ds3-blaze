//! Windows PowerShell scripts run from a temporary file.

use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// Number that keeps the temporary files of concurrent runs apart.
static RUNS: AtomicU32 = AtomicU32::new(0);

/// Exit code a script uses when it lacks administrator rights, the Windows
/// `ERROR_ACCESS_DENIED`.
pub const ACCESS_DENIED: i32 = 5;

/// Process creation flag that runs a console program without a console
/// window, the Windows `CREATE_NO_WINDOW`.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs `script` with the named arguments `args` and returns what it printed.
///
/// The script is written as UTF-8 with a byte order mark to a file in the
/// temporary folder and run with
/// `-File`, which takes it whatever the execution policy and the console code
/// page; the file is removed afterwards. Each argument is passed as
/// `-<name> <value>`. PowerShell runs without a console window of its own.
///
/// # Errors
///
/// Returns the error of writing the file or starting PowerShell, or one with
/// the script's error output when it exits with a failure status; the kind is
/// [`io::ErrorKind::PermissionDenied`] for [`ACCESS_DENIED`].
pub fn run(script: &str, args: &[(&str, String)]) -> io::Result<String> {
    let path = std::env::temp_dir().join(format!(
        "ds3-blaze-{}-{}.ps1",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ));
    // Windows PowerShell reads a script without a byte order mark in the ANSI
    // code page, which turns a path outside ASCII, such as a user folder in
    // Cyrillic, into another path; the mark makes it read UTF-8.
    std::fs::write(&path, format!("\u{FEFF}{script}"))?;
    let mut command = Command::new("powershell");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&path);
    for (name, value) in args {
        command.arg(format!("-{name}")).arg(value);
    }
    // The window has no console, so Windows would open one for PowerShell;
    // the output still arrives through the pipes `output` sets up.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    let output = command.output();
    let _ = std::fs::remove_file(&path);
    let output = output?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    if output.status.code() == Some(ACCESS_DENIED) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the change needs administrator rights",
        ));
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "PowerShell failed with {}: {}",
        output.status,
        error.trim()
    )))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_script_keeps_text_outside_ascii() {
        let text = r"C:\Users\Игрок\Загрузки\ds3-blaze™.exe";
        let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n'{text}'\n");
        assert_eq!(run(&script, &[]).expect("runs").trim(), text);
    }
}
