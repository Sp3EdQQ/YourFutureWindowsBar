//! Port of `src/runtime/proc.ts`: child processes with no console window.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Starts a hidden process without keeping the dock alive: detached (no console window), outside
/// the dock's job object when the job allows it.
pub fn run(args: &[&str]) {
    let Some((exe, rest)) = args.split_first() else {
        elog!("[process] Missing executable");
        return;
    };
    let spawn = |flags: u32| {
        Command::new(exe)
            .args(rest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let detached = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // A job that forbids breakaway refuses the flag: start inside the job then.
    if let Err(error) = spawn(detached | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(detached)) {
        elog!("[process] {exe}: {error}");
    }
}

/// Exit code and standard output of a finished program.
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
}

/// Runs a console program with no console window and returns its stdout (blocking: call it from a
/// worker, `rt::spawn`). An error starting it is an `Err`, as the original's rejected promise.
pub fn output(args: &[&str]) -> std::io::Result<Output> {
    let (exe, rest) = args
        .split_first()
        .ok_or_else(|| std::io::Error::other("Missing executable"))?;
    let out = Command::new(exe)
        .args(rest)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    Ok(Output {
        code: out.status.code().unwrap_or(-1),
        stdout: decode_console(&out.stdout),
    })
}

/// Console output as text: UTF-16LE when it says so (a BOM, or NULs in every other byte, as
/// schtasks writes XML), UTF-8 otherwise.
pub fn decode_console(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xff, 0xfe])
        || (bytes.len() >= 4
            && bytes.len().is_multiple_of(2)
            && bytes.iter().skip(1).step_by(2).take(64).all(|&b| b == 0));
    if utf16 {
        let body = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
        return String::from_utf16_lossy(&crate::native::wide::utf16le_units(body));
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// FNV-1a 64-bit, independent of the standard library's randomized hashers.
pub fn hash(bytes: &[u8]) -> u64 {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        value = (value ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_the_reference() {
        assert_eq!(hash(b""), 0xcbf29ce484222325);
        assert_eq!(hash(b"a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn console_text_in_both_encodings() {
        assert_eq!(decode_console(b"ok"), "ok");
        let utf16: Vec<u8> = "<Enabled>".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_console(&utf16), "<Enabled>");
    }

    #[test]
    fn output_reads_stdout() {
        let out = output(&["cmd.exe", "/c", "echo hi"]).unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.trim(), "hi");
    }
}
