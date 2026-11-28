//! Port of `src/native/locale-format.ts`: dates and times in the user's Windows regional formats
//! (Settings > Time & language > Language & region > Regional format), formatted by Windows
//! itself, as the taskbar clock does. Times are epoch ms (the original's `Date`).

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS,
    TIME_NOSECONDS,
};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::core::{HSTRING, PCWSTR};

use super::registry::read_user_dword;
use crate::services::clock::local::local_time;

/// Epoch ms → UTC SYSTEMTIME (a zone's wall clock is read from these fields).
pub fn utc_time(ms: f64) -> SYSTEMTIME {
    let t = ((ms + 11_644_473_600_000.0) * 10_000.0) as u64;
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut st = SYSTEMTIME::default();
    unsafe {
        let _ = FileTimeToSystemTime(&ft, &mut st);
    }
    st
}

fn text(buf: &[u16], n: i32) -> String {
    if n > 1 {
        String::from_utf16_lossy(&buf[..(n - 1) as usize])
    } else {
        String::new()
    }
}

/// The user's short time ("23:24", "11:24 PM"), with seconds only when asked. `utc` formats the
/// UTC fields (a zone's time shifted into UTC, for the world clocks).
pub fn format_time(ms: f64, seconds: bool, utc: bool) -> String {
    let st = if utc { utc_time(ms) } else { local_time(ms) };
    let flags = if seconds { TIME_FORMAT_FLAGS(0) } else { TIME_NOSECONDS };
    let mut buf = [0u16; 128];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), flags, Some(&st), PCWSTR::null(), Some(&mut buf)) };
    text(&buf, n)
}

/// The user's short ("17/11/2026") or long ("terça-feira, 17 de novembro de 2026") date.
pub fn format_date(ms: f64, long: bool) -> String {
    let st = local_time(ms);
    let flags = if long { DATE_LONGDATE } else { DATE_SHORTDATE };
    let mut buf = [0u16; 128];
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            flags,
            Some(&st),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    text(&buf, n)
}

/// The short date without its year ("19/11"), in Windows' own order and separator: what its
/// vertical taskbar's clock shows under the time.
pub fn format_day_month(ms: f64) -> String {
    let d = format_date(ms, false);
    let b = d.as_bytes();
    // `^\d{4}[./-]` (year first) or `[./-]\d{2,4}$` (year last).
    if b.len() > 5 && b[..4].iter().all(u8::is_ascii_digit) && matches!(b[4], b'.' | b'/' | b'-') {
        return d[5..].to_string();
    }
    if let Some(i) = d.rfind(['.', '/', '-']) {
        let tail = &d[i + 1..];
        if (2..=4).contains(&tail.len()) && tail.bytes().all(|c| c.is_ascii_digit()) {
            return d[..i].to_string();
        }
    }
    d
}

/// A date picture in the user's language, e.g. "ddd" for the abbreviated weekday.
pub fn format_date_picture(ms: f64, picture: &str) -> String {
    let st = local_time(ms);
    let pic = HSTRING::from(picture);
    let mut buf = [0u16; 128];
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(&st),
            &pic,
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    text(&buf, n)
}

/// Settings > Personalization > Taskbar > "Show seconds in system tray clock".
pub fn clock_shows_seconds() -> bool {
    read_user_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced",
        "ShowSecondsInSystemClock",
    ) == Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_through_windows() {
        let now = crate::services::clock::now_ms();
        assert!(!format_time(now, false, false).is_empty());
        assert!(!format_date(now, false).is_empty());
        assert!(!format_date_picture(now, "ddd").is_empty());
        assert!(format_day_month(now).len() < format_date(now, false).len());
    }
}
