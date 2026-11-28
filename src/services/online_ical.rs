//! Port of `src/services/online-ical.ts`: a minimal iCalendar (RFC 5545) reader for the calendar
//! widget: VEVENTs with DTSTART/DTEND/DURATION in UTC, TZID or floating time, all-day dates, simple
//! DAILY/WEEKLY RRULEs (INTERVAL, COUNT, UNTIL, BYDAY), EXDATE, RECURRENCE-ID overrides and
//! cancelled events.
//!
//! The original resolved TZIDs with `Intl.DateTimeFormat` (the runtime's ICU). Windows ships ICU
//! too (icu.dll, Windows 10 1903+): its calendar gives the same IANA offsets. Without it, TZIDs that
//! name Windows zones (or IANA zones the clock widgets know) go through the system's zone database.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarEvent {
    pub uid: String,
    pub title: String,
    pub location: String,
    /// Epoch ms.
    pub start: f64,
    pub end: f64,
    pub all_day: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Zone {
    Utc,
    Local,
    Tz(String),
}

#[derive(Clone, Debug)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

const DAY: f64 = 86_400_000.0;

/// Windows zone names (Outlook/Exchange feeds) to IANA, for the common ones.
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Mountain Standard Time", "America/Denver"),
    ("Central Standard Time", "America/Chicago"),
    ("Eastern Standard Time", "America/New_York"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("India Standard Time", "Asia/Kolkata"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("UTC", "UTC"),
    ("Coordinated Universal Time", "UTC"),
];

// ---------------------------------------------------------------- zones (ICU, then Windows)

type UOpen = unsafe extern "C" fn(*const u16, i32, *const c_char, i32, *mut i32) -> *mut c_void;
type USetMillis = unsafe extern "C" fn(*mut c_void, f64, *mut i32);
type UGet = unsafe extern "C" fn(*const c_void, i32, *mut i32) -> i32;
type UCanonical = unsafe extern "C" fn(*const u16, i32, *mut u16, i32, *mut i8, *mut i32) -> i32;
type UDefault = unsafe extern "C" fn(*mut u16, i32, *mut i32) -> i32;

struct Icu {
    open: UOpen,
    set_millis: USetMillis,
    get: UGet,
    canonical: UCanonical,
    default_zone: UDefault,
}

fn icu() -> Option<&'static Icu> {
    static ICU: OnceLock<Option<Icu>> = OnceLock::new();
    ICU.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("icu.dll")).ok()?;
        macro_rules! f {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(GetProcAddress(
                    lib,
                    PCSTR(concat!($name, "\0").as_ptr()),
                )?)
            };
        }
        Some(Icu {
            open: f!("ucal_open", UOpen),
            set_millis: f!("ucal_setMillis", USetMillis),
            get: f!("ucal_get", UGet),
            canonical: f!("ucal_getCanonicalTimeZoneID", UCanonical),
            default_zone: f!("ucal_getDefaultTimeZone", UDefault),
        })
    })
    .as_ref()
}

const UCAL_GREGORIAN: i32 = 1;
const UCAL_ZONE_OFFSET: i32 = 15;
const UCAL_DST_OFFSET: i32 = 16;

/// The system's time zone as an IANA id ("Europe/Warsaw"), "UTC" when unknown: what
/// `Intl.DateTimeFormat().resolvedOptions().timeZone` gave the original.
pub fn local_zone() -> String {
    let Some(api) = icu() else { return "UTC".into() };
    let mut out = [0u16; 128];
    let mut status = 0i32;
    let n = unsafe { (api.default_zone)(out.as_mut_ptr(), out.len() as i32, &mut status) };
    if status > 0 || n <= 0 {
        return "UTC".into();
    }
    String::from_utf16_lossy(&out[..(n as usize).min(out.len())])
}

/// How a zone is computed, cached per thread (`formatters` in the original); None: unknown.
#[derive(Clone)]
enum Calc {
    /// An ICU calendar in that zone (never closed: one per zone and thread).
    Icu(usize),
    /// A Windows zone key.
    Windows(String),
}

thread_local! {
    static CALCS: RefCell<HashMap<String, Option<Calc>>> = RefCell::new(HashMap::new());
}

fn calc(tz: &str) -> Option<Calc> {
    if let Some(hit) = CALCS.with(|c| c.borrow().get(tz).cloned()) {
        return hit;
    }
    let found = icu_calendar(tz)
        .map(Calc::Icu)
        .or_else(|| windows_key(tz).map(Calc::Windows));
    CALCS.with(|c| c.borrow_mut().insert(tz.to_string(), found.clone()));
    found
}

fn icu_calendar(tz: &str) -> Option<usize> {
    let api = icu()?;
    let id: Vec<u16> = tz.encode_utf16().collect();
    if id.is_empty() {
        return None;
    }
    unsafe {
        // ucal_open falls back to GMT for an unknown zone: check the id first.
        let mut status = 0i32;
        let mut out = [0u16; 128];
        let mut system = 0i8;
        (api.canonical)(
            id.as_ptr(),
            id.len() as i32,
            out.as_mut_ptr(),
            out.len() as i32,
            &mut system,
            &mut status,
        );
        if status > 0 {
            return None;
        }
        let mut status = 0i32;
        let cal = (api.open)(
            id.as_ptr(),
            id.len() as i32,
            c"en_US".as_ptr(),
            UCAL_GREGORIAN,
            &mut status,
        );
        (status <= 0 && !cal.is_null()).then_some(cal as usize)
    }
}

/// A Windows zone key for `tz`: itself when Windows knows it, or the key of an IANA zone the clock
/// widgets offer.
fn windows_key(tz: &str) -> Option<String> {
    use crate::native::clocks::{ZONE_OPTIONS, zone_offset};
    if zone_offset(tz, 0.0).is_some() {
        return Some(tz.to_string());
    }
    ZONE_OPTIONS
        .iter()
        .find(|z| z.value == tz)
        .and_then(|z| z.windows)
        .map(str::to_string)
}

/// An IANA zone the runtime knows for a TZID, or None (then the time is read as local).
fn resolve_zone(tzid: &str) -> Option<String> {
    let raw = tzid.strip_prefix('"').unwrap_or(tzid);
    let raw = raw.strip_suffix('"').unwrap_or(raw).trim();
    let mapped = WINDOWS_ZONES
        .iter()
        .find(|(k, _)| *k == raw)
        .map(|(_, v)| v.to_string());
    let parts: Vec<&str> = raw.split('/').collect();
    let tail = parts[parts.len().saturating_sub(2)..].join("/");
    [Some(raw.to_string()), mapped, Some(tail)]
        .into_iter()
        .flatten()
        .filter(|c| !c.is_empty())
        .find(|c| calc(c).is_some())
}

/// Offset (ms) of tz at instant t: wall clock minus UTC.
fn zone_offset(t: f64, tz: &str) -> f64 {
    match calc(tz) {
        Some(Calc::Icu(cal)) => {
            let Some(api) = icu() else { return 0.0 };
            let cal = cal as *mut c_void;
            unsafe {
                let mut status = 0i32;
                (api.set_millis)(cal, t, &mut status);
                let zone = (api.get)(cal, UCAL_ZONE_OFFSET, &mut status);
                let dst = (api.get)(cal, UCAL_DST_OFFSET, &mut status);
                if status > 0 { 0.0 } else { (zone + dst) as f64 }
            }
        }
        Some(Calc::Windows(key)) => crate::native::clocks::zone_offset(&key, t).unwrap_or(0) as f64 * 60_000.0,
        None => 0.0,
    }
}

// ---------------------------------------------------------------- civil dates

/// `Date.UTC(y, m - 1, d, h, mi, s)` (months and days may overflow, as in JavaScript).
pub fn utc_ms(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64) -> f64 {
    let y = y + (m - 1).div_euclid(12);
    let m = (m - 1).rem_euclid(12) + 1;
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468 + (d - 1);
    ((days * 24 + h) * 60 + mi) as f64 * 60_000.0 + s as f64 * 1000.0
}

/// The UTC fields of epoch ms: (year, month 1–12, day, hour, minute, second).
pub fn utc_fields(ms: f64) -> (i64, i64, i64, i64, i64, i64) {
    let total = (ms / 1000.0).floor() as i64;
    let days = total.div_euclid(86_400);
    let secs = total.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
}

/// `new Date(ms).getUTCDay()`: 0 = Sunday.
pub fn utc_day(ms: f64) -> i64 {
    ((ms / DAY).floor() as i64 + 4).rem_euclid(7)
}

/// `Date.parse` for the ISO 8601 stamps the APIs send: "2026-11-26" (UTC), "2026-11-26T10:00:00.123Z",
/// "…+01:00" / "+0100" / "+01", a space instead of the "T", and local time without a zone.
pub fn parse_date(s: &str) -> Option<f64> {
    let s = s.trim();
    let b = s.as_bytes();
    let (y, mo, d) = (digits(b, 0, 4)?, digits(b, 5, 2)?, digits(b, 8, 2)?);
    if b[4] != b'-' || b[7] != b'-' || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if b.len() == 10 {
        return Some(utc_ms(y, mo, d, 0, 0, 0));
    }
    if !matches!(b.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let (h, mi) = (digits(b, 11, 2)?, digits(b, 14, 2)?);
    if b.get(13) != Some(&b':') {
        return None;
    }
    let mut at = 16;
    let mut sec = 0;
    let mut ms = 0.0;
    if b.get(at) == Some(&b':') {
        sec = digits(b, at + 1, 2)?;
        at += 3;
        if b.get(at) == Some(&b'.') {
            let n = b[at + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let frac = &s[at + 1..at + 1 + n];
            ms = format!("0.{frac}").parse::<f64>().unwrap_or(0.0) * 1000.0;
            ms = ms.floor();
            at += 1 + n;
        }
    }
    if h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let wall = utc_ms(y, mo, d, h, mi, sec) + ms;
    let rest = &s[at..];
    if rest.is_empty() {
        return Some(local_to_epoch(wall - ms) + ms);
    }
    if rest == "Z" || rest == "z" {
        return Some(wall);
    }
    let sign = match rest.as_bytes()[0] {
        b'+' => 1.0,
        b'-' => -1.0,
        _ => return None,
    };
    let zone: String = rest[1..].chars().filter(|c| *c != ':').collect();
    let (oh, om) = match zone.len() {
        2 => (zone.parse::<i64>().ok()?, 0),
        4 => (zone[..2].parse::<i64>().ok()?, zone[2..].parse::<i64>().ok()?),
        _ => return None,
    };
    Some(wall - sign * (oh * 60 + om) as f64 * 60_000.0)
}

/// The local wall clock (fields of `wall` read as local time) as epoch ms.
fn local_to_epoch(wall: f64) -> f64 {
    let (y, m, d, h, mi, s) = utc_fields(wall);
    let t = SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDay: d as u16,
        wHour: h as u16,
        wMinute: mi as u16,
        wSecond: s as u16,
        ..Default::default()
    };
    crate::services::clock::local::from_local(&t)
}

/// Wall-clock fields packed as Date.UTC(...) to the real instant in zone.
fn to_epoch(wall: f64, zone: &Zone) -> f64 {
    match zone {
        Zone::Utc => wall,
        Zone::Local => local_to_epoch(wall),
        Zone::Tz(tz) => {
            let t = wall - zone_offset(wall, tz);
            wall - zone_offset(t, tz)
        }
    }
}

// ---------------------------------------------------------------- properties

#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    wall: f64,
    zone: Zone,
    all_day: bool,
}

fn digits(s: &[u8], at: usize, n: usize) -> Option<i64> {
    let part = s.get(at..at + n)?;
    if !part.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(part).ok()?.parse().ok()
}

fn parse_stamp(prop: &Prop) -> Option<Stamp> {
    let v = prop.value.trim();
    let b = v.as_bytes();
    // ^(\d{4})(\d{2})(\d{2})(?:T(\d{2})(\d{2})(\d{2})?(Z)?)?
    let (y, mo, d) = (digits(b, 0, 4)?, digits(b, 4, 2)?, digits(b, 6, 2)?);
    let mut time = None;
    if b.get(8) == Some(&b'T')
        && let (Some(h), Some(mi)) = (digits(b, 9, 2), digits(b, 11, 2))
    {
        let sec = digits(b, 13, 2);
        let z_at = if sec.is_some() { 15 } else { 13 };
        time = Some((h, mi, sec.unwrap_or(0), b.get(z_at) == Some(&b'Z')));
    }
    let (h, mi, s, utc) = time.unwrap_or((0, 0, 0, false));
    let wall = utc_ms(y, mo, d, h, mi, s);
    if time.is_none() || prop.param("VALUE") == Some("DATE") {
        return Some(Stamp {
            wall,
            zone: Zone::Local,
            all_day: true,
        });
    }
    if utc {
        return Some(Stamp {
            wall,
            zone: Zone::Utc,
            all_day: false,
        });
    }
    let tz = prop.param("TZID").and_then(resolve_zone);
    let zone = match tz {
        Some(tz) if tz == "UTC" => Zone::Utc,
        Some(tz) => Zone::Tz(tz),
        None => Zone::Local,
    };
    Some(Stamp {
        wall,
        zone,
        all_day: false,
    })
}

/// `n` + `unit` at the start of `s` (a regex group like `(?:(\d+)W)?`): the number and the rest.
fn unit(s: &str, unit: char) -> (i64, &str) {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n > 0 && s[n..].starts_with(unit) {
        (s[..n].parse().unwrap_or(0), &s[n + 1..])
    } else {
        (0, s)
    }
}

/// ISO 8601 durations as RFC 5545 writes them (`-P1DT2H`); 0 for anything else.
fn parse_duration(v: &str) -> f64 {
    let v = v.trim();
    let (negative, rest) = match v.as_bytes().first() {
        Some(b'-') => (true, &v[1..]),
        Some(b'+') => (false, &v[1..]),
        _ => (false, v),
    };
    let Some(rest) = rest.strip_prefix('P') else { return 0.0 };
    let (weeks, rest) = unit(rest, 'W');
    let (days, rest) = unit(rest, 'D');
    let (mut hours, mut minutes, mut seconds, mut rest) = (0, 0, 0, rest);
    if let Some(t) = rest.strip_prefix('T') {
        let (h, r) = unit(t, 'H');
        let (m, r) = unit(r, 'M');
        let (s, r) = unit(r, 'S');
        (hours, minutes, seconds, rest) = (h, m, s, r);
    }
    if !rest.is_empty() {
        return 0.0;
    }
    let ms = (weeks * 7 + days) as f64 * DAY
        + hours as f64 * 3_600_000.0
        + minutes as f64 * 60_000.0
        + seconds as f64 * 1000.0;
    if negative { -ms } else { ms }
}

/// Text values: `\n` becomes a space, `\,` `\;` `\\` their character.
fn unescape(v: &str) -> String {
    let mut a = String::with_capacity(v.len());
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('n' | 'N')) {
            chars.next();
            a.push(' ');
        } else {
            a.push(c);
        }
    }
    let mut b = String::with_capacity(a.len());
    let mut chars = a.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some(',' | ';' | '\\')) {
            b.push(chars.next().unwrap_or(c));
        } else {
            b.push(c);
        }
    }
    b.trim().to_string()
}

/// `NAME;P=V;P="V:x":VALUE` (colons inside quoted params are not the separator).
fn parse_line(line: &str) -> Option<Prop> {
    let mut quoted = false;
    let mut at = None;
    for (i, c) in line.char_indices() {
        if c == '"' {
            quoted = !quoted;
        } else if c == ':' && !quoted {
            at = Some(i);
            break;
        }
    }
    let i = at?;
    let mut head = line[..i].split(';');
    let name = head.next().unwrap_or("").to_uppercase();
    let params = head
        .filter_map(|p| {
            let eq = p.find('=').filter(|&e| e > 0)?;
            let v = &p[eq + 1..];
            let v = v.strip_prefix('"').unwrap_or(v);
            let v = v.strip_suffix('"').unwrap_or(v);
            Some((p[..eq].to_uppercase(), v.to_string()))
        })
        .collect();
    Some(Prop {
        name,
        params,
        value: line[i + 1..].to_string(),
    })
}

const WEEKDAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

#[derive(Clone, Debug)]
struct Rule {
    daily: bool,
    interval: f64,
    count: f64,
    until: f64,
    by_day: Vec<i64>,
}

/// JavaScript's `Number(s)` for the plain decimal numbers a rule holds (NaN otherwise).
fn js_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_rule(v: &str, start: &Stamp) -> Option<Rule> {
    let mut parts: HashMap<String, String> = HashMap::new();
    for kv in v.split(';') {
        let mut it = kv.split('=');
        let (k, val) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
        if !k.is_empty() && !val.is_empty() {
            parts.insert(k.to_uppercase(), val.to_string());
        }
    }
    let freq = parts.get("FREQ").map(String::as_str).unwrap_or("");
    if freq != "DAILY" && freq != "WEEKLY" {
        return None;
    }
    let mut until = f64::INFINITY;
    if let Some(u) = parts.get("UNTIL") {
        let prop = Prop {
            name: "UNTIL".into(),
            params: Vec::new(),
            value: u.clone(),
        };
        if let Some(s) = parse_stamp(&prop) {
            until = if s.all_day {
                to_epoch(s.wall + DAY - 1.0, &start.zone)
            } else {
                to_epoch(s.wall, &s.zone)
            };
        }
    }
    let by_day = parts
        .get("BYDAY")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .filter_map(|d| {
            // `d.replace(/^[+-]?\d+/, "")`: the ordinal before the day goes.
            let rest = d.strip_prefix(['+', '-']).unwrap_or(d);
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            let day = if n > 0 { &rest[n..] } else { d };
            WEEKDAYS.iter().position(|w| *w == day).map(|i| i as i64)
        })
        .collect();
    let or = |key: &str, fallback: f64| {
        let n = parts.get(key).map_or(0.0, |v| js_number(v));
        if n == 0.0 || n.is_nan() { fallback } else { n }
    };
    Some(Rule {
        daily: freq == "DAILY",
        interval: or("INTERVAL", 1.0).max(1.0),
        count: or("COUNT", f64::INFINITY),
        until,
        by_day,
    })
}

/// Wall-clock start times (as Date.UTC values) of the recurrence, up to `to_wall`.
fn expand(start: &Stamp, rule: &Rule, to_wall: f64) -> Vec<f64> {
    let mut out = Vec::new();
    let mut n = 0.0;
    if rule.daily {
        let mut wall = start.wall;
        while wall <= to_wall && n < rule.count && n < 20_000.0 {
            out.push(wall);
            wall += rule.interval * DAY;
            n += 1.0;
        }
        return out;
    }
    let days: Vec<i64> = if rule.by_day.is_empty() {
        vec![utc_day(start.wall)]
    } else {
        let mut d = rule.by_day.clone();
        d.sort_by_key(|d| (d + 6) % 7);
        d
    };
    // Weeks start on Monday (WKST default).
    let dow = (utc_day(start.wall) + 6) % 7;
    let mut week = start.wall - dow as f64 * DAY;
    let mut w = 0;
    while w < 5_000 && week <= to_wall {
        for d in &days {
            let wall = week + ((d + 6) % 7) as f64 * DAY;
            if wall < start.wall {
                continue;
            }
            if n >= rule.count || wall > to_wall {
                return out;
            }
            n += 1.0;
            out.push(wall);
        }
        w += 1;
        week += rule.interval * 7.0 * DAY;
    }
    out
}

/// Events overlapping [from, to] (epoch ms), sorted by start.
pub fn parse_ics(text: &str, from: f64, to: f64) -> Vec<CalendarEvent> {
    // Long lines are folded: a line break followed by a space or a tab continues the line.
    let text = text.replace("\r\n", "\n");
    let mut unfolded = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' && matches!(chars.peek(), Some(' ' | '\t')) {
            chars.next();
        } else {
            unfolded.push(c);
        }
    }
    let mut raw: Vec<Vec<Prop>> = Vec::new();
    let mut current: Option<Vec<Prop>> = None;
    let mut depth = 0;
    for line in unfolded.split('\n') {
        if line == "BEGIN:VEVENT" {
            current = Some(Vec::new());
            depth = 0;
        } else if line == "END:VEVENT" {
            if let Some(c) = current.take() {
                raw.push(c);
            }
        } else if let Some(c) = current.as_mut() {
            if line.starts_with("BEGIN:") {
                depth += 1;
            } else if line.starts_with("END:") {
                depth -= 1;
            } else if depth == 0
                && let Some(p) = parse_line(line)
            {
                c.push(p);
            }
        }
    }
    let get = |props: &'_ [Prop], name: &str| -> Option<Prop> { props.iter().find(|p| p.name == name).cloned() };
    // RECURRENCE-ID overrides replace that instance of the master series.
    let mut overridden: HashMap<String, Vec<f64>> = HashMap::new();
    for props in &raw {
        let uid = get(props, "UID").map(|p| p.value).unwrap_or_default();
        if let Some(s) = get(props, "RECURRENCE-ID").as_ref().and_then(parse_stamp) {
            overridden.entry(uid).or_default().push(to_epoch(s.wall, &s.zone));
        }
    }
    let mut out = Vec::new();
    for props in &raw {
        if get(props, "STATUS").is_some_and(|p| p.value.to_uppercase() == "CANCELLED") {
            continue;
        }
        let Some(start) = get(props, "DTSTART").as_ref().and_then(parse_stamp) else {
            continue;
        };
        let uid = get(props, "UID").map(|p| p.value).unwrap_or_default();
        let title = get(props, "SUMMARY").map_or_else(|| "(bez tytułu)".to_string(), |p| unescape(&p.value));
        let title = if title.is_empty() {
            "(bez tytułu)".to_string()
        } else {
            title
        };
        let location = get(props, "LOCATION").map(|p| unescape(&p.value)).unwrap_or_default();
        let first = to_epoch(start.wall, &start.zone);
        let duration = match get(props, "DTEND").as_ref().and_then(parse_stamp) {
            Some(end) => to_epoch(end.wall, &end.zone) - first,
            None => match get(props, "DURATION") {
                Some(d) => parse_duration(&d.value),
                None if start.all_day => DAY,
                None => 0.0,
            },
        };
        let mut push = |s: f64| {
            let e = s + duration.max(0.0);
            if e >= from && s <= to {
                out.push(CalendarEvent {
                    uid: uid.clone(),
                    title: title.clone(),
                    location: location.clone(),
                    start: s,
                    end: e,
                    all_day: start.all_day,
                });
            }
        };
        let rule = match get(props, "RRULE") {
            Some(r) if get(props, "RECURRENCE-ID").is_none() => parse_rule(&r.value, &start),
            _ => None,
        };
        let Some(rule) = rule else {
            push(first);
            continue;
        };
        let mut excluded = overridden.get(&uid).cloned().unwrap_or_default();
        for p in props.iter().filter(|p| p.name == "EXDATE") {
            for v in p.value.split(',') {
                let one = Prop {
                    value: v.to_string(),
                    ..p.clone()
                };
                if let Some(s) = parse_stamp(&one) {
                    excluded.push(to_epoch(s.wall, if s.all_day { &start.zone } else { &s.zone }));
                }
            }
        }
        // Generous wall-clock bound: zones are at most ±14 h from UTC.
        let to_wall = to + DAY;
        for wall in expand(&start, &rule, to_wall) {
            let s = to_epoch(wall, &start.zone);
            if s > rule.until {
                break;
            }
            if !excluded.contains(&s) {
                push(s);
            }
        }
    }
    out.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then((b.all_day as u8).cmp(&(a.all_day as u8)))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f64 = 3_600_000.0;

    fn ics(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{events}END:VCALENDAR\r\n")
    }

    #[test]
    fn civil_dates() {
        assert_eq!(utc_ms(1970, 1, 1, 0, 0, 0), 0.0);
        assert_eq!(utc_ms(2026, 11, 26, 18, 45, 0), 1_795_718_700_000.0);
        assert_eq!(utc_ms(2026, 13, 1, 0, 0, 0), utc_ms(2027, 1, 1, 0, 0, 0));
        assert_eq!(utc_fields(1_795_718_730_000.0), (2026, 11, 26, 18, 45, 30));
        // 26 Nov 2026 is a Thursday.
        assert_eq!(utc_day(utc_ms(2026, 11, 26, 12, 0, 0)), 4);
    }

    #[test]
    fn iso_dates() {
        let t = utc_ms(2026, 11, 26, 18, 45, 0);
        assert_eq!(parse_date("2026-11-26T18:45:00Z"), Some(t));
        assert_eq!(parse_date("2026-11-26T18:45:00.250Z"), Some(t + 250.0));
        assert_eq!(parse_date("2026-11-26T19:45:00+01:00"), Some(t));
        assert_eq!(parse_date("2026-11-26 15:45:00.674981-03"), Some(t + 674.0));
        assert_eq!(parse_date("2026-11-26T20:45:00+0200"), Some(t));
        assert_eq!(parse_date("2026-11-26"), Some(utc_ms(2026, 11, 26, 0, 0, 0)));
        assert_eq!(parse_date("2026-11-26T18:45:00"), Some(local_to_epoch(t)));
        assert_eq!(parse_date("yesterday"), None);
        assert_eq!(parse_date("2026-11-26X"), None);
    }

    #[test]
    fn lines_values_and_durations() {
        let p = parse_line(r#"DTSTART;TZID="America/Sao_Paulo";VALUE=DATE-TIME:20261126T090000"#).unwrap();
        assert_eq!(p.name, "DTSTART");
        assert_eq!(p.param("TZID"), Some("America/Sao_Paulo"));
        assert_eq!(p.value, "20261126T090000");
        let q = parse_line(r#"ATTENDEE;CN="Ana: QA":mailto:ana@example.com"#).unwrap();
        assert_eq!(q.param("CN"), Some("Ana: QA"));
        assert_eq!(q.value, "mailto:ana@example.com");
        assert!(parse_line("no colon here").is_none());
        assert_eq!(
            unescape(r"Sala 3\, piso 2\nBloco B\; fundos "),
            "Sala 3, piso 2 Bloco B; fundos"
        );
        assert_eq!(parse_duration("PT1H30M"), 1.5 * H);
        assert_eq!(parse_duration("P1W"), 7.0 * DAY);
        assert_eq!(parse_duration("-P1DT2H"), -(DAY + 2.0 * H));
        assert_eq!(parse_duration("PT15S"), 15_000.0);
        assert_eq!(parse_duration("1H"), 0.0);
        assert_eq!(parse_duration("PT1H2X"), 0.0);
    }

    #[test]
    fn zones() {
        // UTC and Z stamps never depend on the machine.
        let z = parse_stamp(&parse_line("DTSTART:20261126T090000Z").unwrap()).unwrap();
        assert_eq!((z.zone, z.all_day), (Zone::Utc, false));
        let d = parse_stamp(&parse_line("DTSTART;VALUE=DATE:20261126").unwrap()).unwrap();
        assert!(d.all_day);
        assert_eq!(resolve_zone("Coordinated Universal Time").as_deref(), Some("UTC"));
        // Warsaw is UTC+1 in November and UTC+2 in July, São Paulo UTC−3 all year.
        assert_eq!(
            to_epoch(utc_ms(2026, 11, 26, 9, 0, 0), &Zone::Tz("Europe/Warsaw".into())),
            utc_ms(2026, 11, 26, 8, 0, 0)
        );
        assert_eq!(
            to_epoch(utc_ms(2026, 7, 1, 9, 0, 0), &Zone::Tz("Europe/Warsaw".into())),
            utc_ms(2026, 7, 1, 7, 0, 0)
        );
        // An Outlook feed names Windows zones; a Mozilla one prefixes the IANA id with a path.
        let w = resolve_zone("Central European Standard Time").unwrap();
        assert_eq!(
            to_epoch(utc_ms(2026, 11, 26, 9, 0, 0), &Zone::Tz(w)),
            utc_ms(2026, 11, 26, 8, 0, 0)
        );
        let m = resolve_zone("/mozilla.org/20050126_1/America/Sao_Paulo").unwrap();
        assert_eq!(
            to_epoch(utc_ms(2026, 11, 26, 9, 0, 0), &Zone::Tz(m)),
            utc_ms(2026, 11, 26, 12, 0, 0)
        );
        assert_eq!(resolve_zone("Nowhere/Atlantis"), None);
        assert!(resolve_zone(&local_zone()).is_some());
    }

    #[test]
    fn single_events_overrides_and_cancelled() {
        let text = ics(concat!(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261126T130000Z\r\nDTEND:20261126T140000Z\r\n",
            "SUMMARY:Daily do\r\n  time\r\nLOCATION:Sala 1\\, 2º andar\r\n",
            "BEGIN:VALARM\r\nTRIGGER:-PT10M\r\nSUMMARY:not this\r\nEND:VALARM\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:b\r\nDTSTART:20261126T100000Z\r\nDURATION:PT30M\r\nSTATUS:CANCELLED\r\n",
            "SUMMARY:Cancelada\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:c\r\nDTSTART;VALUE=DATE:20261127\r\nSUMMARY:Feriado\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:d\r\nDTSTART:20261126T120000Z\r\nEND:VEVENT\r\n",
        ));
        let from = utc_ms(2026, 11, 26, 0, 0, 0);
        let events = parse_ics(&text, from, from + 8.0 * DAY);
        let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["(bez tytułu)", "Daily do time", "Feriado"]);
        let daily = &events[1];
        assert_eq!(daily.location, "Sala 1, 2º andar");
        assert_eq!(daily.end - daily.start, H);
        assert!(events[2].all_day);
        assert_eq!(events[2].end - events[2].start, DAY);
    }

    #[test]
    fn weekly_rules_exdates_and_overrides() {
        // Mondays and Wednesdays 09:00 in Warsaw from Mon 16 Nov 2026, 5 times, one skipped, one moved.
        let text = ics(concat!(
            "BEGIN:VEVENT\r\nUID:w\r\nSUMMARY:Planning\r\n",
            "DTSTART;TZID=Europe/Warsaw:20261116T090000\r\nDTEND;TZID=Europe/Warsaw:20261116T093000\r\n",
            "RRULE:FREQ=WEEKLY;BYDAY=WE,MO;COUNT=5\r\n",
            "EXDATE;TZID=Europe/Warsaw:20261118T090000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:w\r\nSUMMARY:Planning (movido)\r\n",
            "RECURRENCE-ID;TZID=Europe/Warsaw:20261123T090000\r\n",
            "DTSTART;TZID=Europe/Warsaw:20261123T110000\r\nDTEND;TZID=Europe/Warsaw:20261123T113000\r\n",
            "END:VEVENT\r\n",
        ));
        let from = utc_ms(2026, 11, 1, 0, 0, 0);
        let events = parse_ics(&text, from, from + 60.0 * DAY);
        let starts: Vec<(f64, &str)> = events.iter().map(|e| (e.start, e.title.as_str())).collect();
        let at = |d, h| utc_ms(2026, 11, d, h, 0, 0);
        assert_eq!(
            starts,
            [
                (at(16, 8), "Planning"),
                (at(23, 10), "Planning (movido)"),
                (at(25, 8), "Planning"),
                (at(30, 8), "Planning"),
            ]
        );
    }

    #[test]
    fn daily_rules_with_until_and_interval() {
        let text = ics(concat!(
            "BEGIN:VEVENT\r\nUID:x\r\nSUMMARY:Stand-up\r\nDTSTART:20261120T120000Z\r\nDURATION:PT15M\r\n",
            "RRULE:FREQ=DAILY;INTERVAL=2;UNTIL=20261128T120000Z\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:y\r\nSUMMARY:Monthly\r\nDTSTART:20261101T120000Z\r\n",
            "RRULE:FREQ=MONTHLY\r\nEND:VEVENT\r\n",
        ));
        let from = utc_ms(2026, 11, 22, 0, 0, 0);
        let events = parse_ics(&text, from, from + 30.0 * DAY);
        let days: Vec<i64> = events.iter().map(|e| utc_fields(e.start).2).collect();
        // 20 (before the window), 22, 24, 26, 28; the MONTHLY rule is read as its first instance only.
        assert_eq!(days, [22, 24, 26, 28]);
    }
}
