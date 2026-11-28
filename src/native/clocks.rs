//! Ports of `src/native/clocks.ts` and `clocks-zones.ts`: Windows' "Additional clocks" (Settings >
//! Time & language > Date & time), and the time zones the clock widgets offer, resolved with the
//! system's own zone database (EnumDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx)
//! so daylight saving matches what the taskbar clock flyout shows.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK};
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, SystemTimeToFileTime,
    SystemTimeToTzSpecificLocalTimeEx,
};
use windows::core::PCWSTR;

use super::locale_format::utc_time;
use super::registry::{read_user_dword, read_user_string};

/// When the additional clocks were read, and their (name, Windows zone key).
type Additional = Option<(f64, Vec<(String, String)>)>;

thread_local! {
    static ZONES: RefCell<HashMap<String, Option<DYNAMIC_TIME_ZONE_INFORMATION>>> = RefCell::new(HashMap::new());
    static ADDITIONAL: RefCell<Additional> = const { RefCell::new(None) };
}

/// The system's DYNAMIC_TIME_ZONE_INFORMATION for a Windows zone key, cached.
fn zone_info(key: &str) -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    if let Some(hit) = ZONES.with(|z| z.borrow().get(key).copied()) {
        return hit;
    }
    let mut found = None;
    for i in 0.. {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        if unsafe { EnumDynamicTimeZoneInformation(i, &mut info) } != 0 {
            break;
        }
        let name = &info.TimeZoneKeyName;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        if String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case(key) {
            found = Some(info);
            break;
        }
    }
    ZONES.with(|z| z.borrow_mut().insert(key.to_string(), found));
    found
}

fn minutes(t: &SYSTEMTIME) -> i64 {
    let mut ft = FILETIME::default();
    unsafe {
        let _ = SystemTimeToFileTime(t, &mut ft);
    }
    (((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) / 600_000_000) as i64
}

/// Minutes the Windows zone is ahead of UTC at `at_ms`, or None if Windows does not know it.
pub fn zone_offset(key: &str, at_ms: f64) -> Option<i32> {
    let info = zone_info(key)?;
    let mut utc = utc_time(at_ms);
    utc.wSecond = 0;
    utc.wMilliseconds = 0;
    let mut local = SYSTEMTIME::default();
    unsafe { SystemTimeToTzSpecificLocalTimeEx(Some(&info), &utc, &mut local) }.ok()?;
    Some((minutes(&local) - minutes(&utc)) as i32)
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdditionalClock {
    pub name: String,
    /// Minutes ahead of UTC right now.
    pub offset: i32,
}

/// The enabled additional clocks (up to two, HKCU\Control Panel\TimeDate\AdditionalClocks\{1,2})
/// with their current UTC offset; the registry is read again every 10 s.
pub fn additional_clocks(now: f64) -> Vec<AdditionalClock> {
    let stale = ADDITIONAL.with(|a| a.borrow().as_ref().is_none_or(|(at, _)| now - at > 10_000.0));
    if stale {
        let mut clocks = Vec::new();
        for i in [1, 2] {
            let sub = format!("Control Panel\\TimeDate\\AdditionalClocks\\{i}");
            if read_user_dword(&sub, "Enable").unwrap_or(0) == 0 {
                continue;
            }
            let zone = read_user_string(&sub, "TzRegKeyName").unwrap_or_default();
            if zone.is_empty() {
                continue;
            }
            let name = read_user_string(&sub, "DisplayName")
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| zone.clone());
            clocks.push((name, zone));
        }
        ADDITIONAL.with(|a| *a.borrow_mut() = Some((now, clocks)));
    }
    ADDITIONAL.with(|a| {
        a.borrow()
            .as_ref()
            .map(|(_, list)| {
                list.iter()
                    .filter_map(|(name, zone)| {
                        zone_offset(zone, now).map(|offset| AdditionalClock {
                            name: name.clone(),
                            offset,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// A zone the widgets offer: an IANA id with its CLDR Windows key and a Polish city label, or
/// "windows:N" for Windows' additional clock N.
#[derive(Clone, Copy, Debug)]
pub struct ZoneOption {
    pub value: &'static str,
    pub label: &'static str,
    pub windows: Option<&'static str>,
}

const fn z(value: &'static str, label: &'static str, windows: &'static str) -> ZoneOption {
    ZoneOption {
        value,
        label,
        windows: Some(windows),
    }
}

pub const ZONE_OPTIONS: &[ZoneOption] = &[
    ZoneOption {
        value: "windows:0",
        label: "Dodatkowy zegar 1 Windows",
        windows: None,
    },
    ZoneOption {
        value: "windows:1",
        label: "Dodatkowy zegar 2 Windows",
        windows: None,
    },
    z("UTC", "UTC", "UTC"),
    z("America/Sao_Paulo", "São Paulo", "E. South America Standard Time"),
    z("America/Manaus", "Manaus", "SA Western Standard Time"),
    z(
        "America/Argentina/Buenos_Aires",
        "Buenos Aires",
        "Argentina Standard Time",
    ),
    z("America/Santiago", "Santiago", "Pacific SA Standard Time"),
    z("America/Bogota", "Bogota", "SA Pacific Standard Time"),
    z("America/Mexico_City", "Meksyk", "Central Standard Time (Mexico)"),
    z("America/New_York", "Nowy Jork", "Eastern Standard Time"),
    z("America/Chicago", "Chicago", "Central Standard Time"),
    z("America/Denver", "Denver", "Mountain Standard Time"),
    z("America/Los_Angeles", "Los Angeles", "Pacific Standard Time"),
    z("Europe/London", "Londyn", "GMT Standard Time"),
    z("Europe/Lisbon", "Lizbona", "GMT Standard Time"),
    z("Europe/Paris", "Paryż", "Romance Standard Time"),
    z("Europe/Madrid", "Madryt", "Romance Standard Time"),
    z("Europe/Berlin", "Berlin", "W. Europe Standard Time"),
    z("Europe/Warsaw", "Warszawa", "Central European Standard Time"),
    z("Europe/Moscow", "Moskwa", "Russian Standard Time"),
    z("Africa/Johannesburg", "Johannesburg", "South Africa Standard Time"),
    z("Asia/Dubai", "Dubai", "Arabian Standard Time"),
    z("Asia/Kolkata", "Mumbaj", "India Standard Time"),
    z("Asia/Shanghai", "Szanghaj", "China Standard Time"),
    z("Asia/Singapore", "Singapur", "Singapore Standard Time"),
    z("Asia/Tokyo", "Tokio", "Tokyo Standard Time"),
    z("Australia/Sydney", "Sydney", "AUS Eastern Standard Time"),
    z("Pacific/Auckland", "Auckland", "New Zealand Standard Time"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct ZoneTime {
    pub label: String,
    /// Minutes ahead of UTC right now.
    pub offset: i32,
    /// The zone's wall clock as epoch ms whose UTC fields read as that wall clock.
    pub wall: f64,
}

/// The current wall clock of a zone option, or None when the zone or the additional clock is missing.
pub fn zone_time(value: &str, now: f64) -> Option<ZoneTime> {
    let (label, offset) = if let Some(n) = value.strip_prefix("windows:") {
        let clock = additional_clocks(now).into_iter().nth(n.parse().ok()?)?;
        (clock.name, clock.offset)
    } else {
        let option = ZONE_OPTIONS.iter().find(|z| z.value == value)?;
        (option.label.to_string(), zone_offset(option.windows?, now)?)
    };
    Some(ZoneTime {
        label,
        offset,
        wall: now + offset as f64 * 60_000.0,
    })
}

/// "UTC−3", "UTC+5:30".
pub fn utc_label(offset: i32) -> String {
    if offset == 0 {
        return "UTC".into();
    }
    let sign = if offset < 0 { '−' } else { '+' };
    let abs = offset.abs();
    let (h, m) = (abs / 60, abs % 60);
    if m > 0 {
        format!("UTC{sign}{h}:{m:02}")
    } else {
        format!("UTC{sign}{h}")
    }
}

/// The user's first day of the week (Regional format), as 0 = Sunday … 6 = Saturday. Windows
/// stores 0 = Monday … 6 = Sunday.
pub fn first_day_of_week() -> u32 {
    let mut buf = [0u16; 8];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut buf)) };
    let win: u32 = if n > 1 {
        String::from_utf16_lossy(&buf[..(n - 1) as usize]).parse().unwrap_or(6)
    } else {
        6
    };
    (win + 1) % 7
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_and_labels() {
        assert_eq!(utc_label(0), "UTC");
        assert_eq!(utc_label(-180), "UTC−3");
        assert_eq!(utc_label(330), "UTC+5:30");
        // Tokyo has no daylight saving: always 9 hours ahead.
        assert_eq!(zone_offset("Tokyo Standard Time", 1_700_000_000_000.0), Some(540));
        assert!(zone_time("Asia/Tokyo", 1_700_000_000_000.0).is_some_and(|z| z.label == "Tokio"));
        assert!(zone_time("Nowhere/Else", 0.0).is_none());
        assert!(first_day_of_week() < 7);
    }
}
