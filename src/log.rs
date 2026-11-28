//! `console.error` of the original: one line to stderr in the debug build (it keeps its console);
//! the release build has none, so its lines go to `windows-bar-rs.log` in the config folder. That
//! file starts over at each launch and stops growing past 1 MB.

use std::io::Write;
use std::sync::Mutex;

/// Writes one diagnostic line, like `console.error` in the TypeScript original.
macro_rules! elog {
    ($($arg:tt)*) => {
        $crate::log::write(format_args!($($arg)*))
    };
}

const MAX_BYTES: u64 = 1 << 20;

pub fn write(args: std::fmt::Arguments) {
    if cfg!(debug_assertions) {
        eprintln!("{args}");
    } else {
        to_file(args);
    }
}

/// Appends a line to the log file (from any thread); a line it cannot write is dropped.
fn to_file(args: std::fmt::Arguments) {
    static FILE: Mutex<Option<(std::fs::File, u64)>> = Mutex::new(None);
    let mut slot = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        let dir = crate::config::config_dir();
        let _ = std::fs::create_dir_all(dir);
        let Ok(file) = std::fs::File::create(dir.join("windows-bar-rs.log")) else {
            return;
        };
        *slot = Some((file, 0));
    }
    let Some((file, written)) = slot.as_mut() else { return };
    if *written > MAX_BYTES {
        return;
    }
    let line = format!("{} {args}\n", timestamp());
    if file.write_all(line.as_bytes()).is_ok() {
        *written += line.len() as u64;
    }
}

/// The local time of day, "14:05:09.123".
fn timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
