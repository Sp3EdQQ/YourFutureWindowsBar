//! Port of `src/services/finance-providers.ts`: read-only fetchers for the finance widgets.
//! Revenue providers return the last `days` local calendar days of revenue (last entry = today) in
//! major units, net and, where the API has it, gross; markets return a price, its change and a
//! short close series. Results are cached briefly so several widgets (e.g. Total Revenue and a
//! provider tile) share one request.
//!
//! The original's promises are callbacks here (`Cb<T>`), run on the UI thread; the requests run on
//! workers (net::remote, net::http). Money is formatted as Intl.NumberFormat("pl-PL") does.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Value, json};
use windows::Win32::Foundation::SYSTEMTIME;

use crate::net::http::{HttpError, request};
use crate::net::remote::{expire_remote, remote_get};
use crate::rt;
use crate::services::clock::local::{from_local, local_time};
use crate::services::clock::now_ms;
use crate::services::hardware_perf::pl_number;

pub const DAY_MS: f64 = 86_400_000.0;
const UA: (&str, &str) = ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)");

/// What a fetch hands back when it ends (the original's `Promise<T>`).
pub type Cb<T> = Box<dyn FnOnce(Result<T, HttpError>)>;
/// A fetch not started yet: give it the callback to run it.
pub type Task<T> = Box<dyn FnOnce(Cb<T>)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Revenue {
    /// Net revenue per local day, oldest first; the last entry is today.
    pub daily: Vec<f64>,
    /// Gross revenue per day (same buckets), when the provider exposes it.
    pub gross: Option<Vec<f64>>,
    pub currency: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quote {
    pub price: f64,
    /// Percent change against the previous close (or the start of the window).
    pub change: f64,
    pub series: Vec<f64>,
    pub currency: String,
    pub name: Option<String>,
    /// The exchange is outside its regular session: the price stays put until it opens.
    pub closed: bool,
    /// The value `change` compares against (previous close, start of the window…), in the quote's currency.
    pub reference: Option<f64>,
    /// When `reference` was taken (epoch ms), when known.
    pub reference_at: Option<f64>,
    /// When `price` was taken (epoch ms): the ECB fix date for currencies.
    pub as_of: Option<f64>,
}

/// A dated value (epoch ms), for the chart panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub at: f64,
    pub v: f64,
}

/// A dated series and what it is in, oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub points: Vec<Point>,
    pub currency: String,
    pub name: Option<String>,
    /// When the last value was taken (epoch ms).
    pub as_of: f64,
    /// Sample data (a tile without credentials), for the chart panel's header.
    pub demo: bool,
}

fn fail(name: &str, status: u16) -> HttpError {
    HttpError {
        status,
        message: format!("{name} {status}"),
    }
}

// ---------------------------------------------------------------- local calendar days

/// A local calendar day: year, month 0-11 (as JS `getMonth`), day of the month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Day {
    pub y: i64,
    pub m0: i64,
    pub d: i64,
}

impl Day {
    pub fn new(y: i64, m0: i64, d: i64) -> Day {
        Day { y, m0, d }
    }
    fn days(self) -> i64 {
        civil_days(self.y, self.m0, self.d)
    }
}

/// Today, local.
pub fn today() -> Day {
    let t = local_time(now_ms());
    Day::new(t.wYear as i64, t.wMonth as i64 - 1, t.wDay as i64)
}

/// Days since 1970-01-01 of the date `new Date(y, m0, d)` lands on: months and days out of range
/// roll over as in JavaScript (day 0 is the last day of the month before).
pub fn civil_days(y: i64, m0: i64, d: i64) -> i64 {
    let y = y + m0.div_euclid(12);
    let m = m0.rem_euclid(12) + 1;
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468 + (d - 1)
}

/// The calendar date `days` days after 1970-01-01.
pub fn civil_from_days(days: i64) -> Day {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    Day::new(y, m - 1, d)
}

/// Days of month `m0` of year `y` (`new Date(y, m0 + 1, 0).getDate()`).
pub fn days_in_month(y: i64, m0: i64) -> i64 {
    civil_days(y, m0 + 1, 1) - civil_days(y, m0, 1)
}

/// The local midnight starting the day of `ms`.
pub fn midnight(ms: f64) -> f64 {
    let mut t = local_time(ms);
    t.wHour = 0;
    t.wMinute = 0;
    t.wSecond = 0;
    t.wMilliseconds = 0;
    from_local(&t)
}

/// A local wall-clock time as epoch ms (`new Date(y, m0, d, h)`).
pub fn local_ms(day: Day, hour: u16) -> f64 {
    let n = civil_from_days(day.days());
    let t = SYSTEMTIME {
        wYear: n.y as u16,
        wMonth: (n.m0 + 1) as u16,
        wDay: n.d as u16,
        wHour: hour,
        ..Default::default()
    };
    from_local(&t)
}

// ---------------------------------------------------------------- periods

/// A revenue period: the last N days, the month so far, the whole previous month or the last 12 months.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    D7,
    D30,
    Month,
    PrevMonth,
    D90,
    D365,
}

impl Period {
    pub fn key(self) -> &'static str {
        match self {
            Period::D7 => "7d",
            Period::D30 => "30d",
            Period::Month => "month",
            Period::PrevMonth => "prevmonth",
            Period::D90 => "90d",
            Period::D365 => "365d",
        }
    }
    /// `periodLabels`: the period under a tile's chart.
    pub fn label(self) -> &'static str {
        match self {
            Period::D7 => "7 dni",
            Period::D30 => "30 dni",
            Period::Month => "w tym miesiącu",
            Period::PrevMonth => "poprzedni miesiąc",
            Period::D90 => "90 dni",
            Period::D365 => "12 miesięcy",
        }
    }
}

pub fn as_period(value: &str) -> Period {
    match value {
        "7d" => Period::D7,
        "month" => Period::Month,
        "prevmonth" => Period::PrevMonth,
        "90d" => Period::D90,
        "365d" => Period::D365,
        _ => Period::D30,
    }
}

/// What a revenue change compares against: the equal period before it or the same days a year earlier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareTo {
    Previous,
    Year,
}

impl CompareTo {
    pub fn key(self) -> &'static str {
        match self {
            CompareTo::Previous => "previous",
            CompareTo::Year => "year",
        }
    }
}

pub fn as_compare_to(value: &str) -> CompareTo {
    if value == "year" {
        CompareTo::Year
    } else {
        CompareTo::Previous
    }
}

fn previous_month_days(t: Day) -> i64 {
    days_in_month(t.y, t.m0 - 1)
}

/// Days of a span [from, to], both counted in days before today (0 = today) and included.
pub type Span = (i64, i64);

/// Days in the period, today included ("month" = from the 1st).
pub fn period_length(period: Period, t: Day) -> i64 {
    let (from, to) = period_span(period, t);
    from - to + 1
}

/// The period as days before today.
pub fn period_span(period: Period, t: Day) -> Span {
    match period {
        Period::Month => (t.d - 1, 0),
        Period::PrevMonth => (t.d + previous_month_days(t) - 1, t.d),
        Period::D7 => (6, 0),
        Period::D90 => (89, 0),
        Period::D365 => (364, 0),
        Period::D30 => (29, 0),
    }
}

/// Days before today of the same calendar day one year earlier than `days_ago` days ago.
fn year_back(days_ago: i64, t: Day) -> i64 {
    let today = t.days();
    let day = civil_from_days(today - days_ago);
    today - civil_days(day.y - 1, day.m0, day.d)
}

/// The span a period is compared with: the equal span right before it (the same days of last month
/// for "month", the month before for "prevmonth") or the same calendar days one year earlier.
pub fn compare_span(period: Period, to: CompareTo, t: Day) -> Span {
    let (from, end) = period_span(period, t);
    if to == CompareTo::Year {
        return (year_back(from, t), year_back(end, t));
    }
    match period {
        Period::Month => {
            let days = previous_month_days(t);
            let n = from + 1;
            (from + days, from + days - (n.min(days) - 1))
        }
        Period::PrevMonth => {
            let days = days_in_month(t.y, t.m0 - 2);
            (from + days, from + 1)
        }
        _ => {
            let n = from - end + 1;
            (from + n, from + 1)
        }
    }
}

/// History sizes fetched; several period choices share one request.
const HISTORY_TIERS: [usize; 6] = [31, 62, 93, 186, 366, 731];

/// Days of history to fetch for the period (and the one it is compared with, when comparing). Never below 31.
pub fn history_days(period: Period, compare: Option<CompareTo>, t: Day) -> usize {
    let need = match compare {
        Some(to) => compare_span(period, to, t).0,
        None => period_span(period, t).0,
    } + 1;
    HISTORY_TIERS
        .iter()
        .copied()
        .find(|&tier| tier as i64 >= need)
        .unwrap_or(HISTORY_TIERS[HISTORY_TIERS.len() - 1])
}

fn sum(values: &[f64]) -> f64 {
    values.iter().sum()
}

/// The days of a span of `daily` (last entry = today), oldest first; what the history holds of it.
pub fn span_days(daily: &[f64], span: Span) -> &[f64] {
    let n = daily.len() as i64;
    let start = (n - 1 - span.0).max(0);
    let end = (n - span.1).max(0);
    if start >= end {
        return &[];
    }
    &daily[start as usize..end as usize]
}

/// The days of the period, oldest first.
pub fn period_days(daily: &[f64], period: Period, t: Day) -> &[f64] {
    span_days(daily, period_span(period, t))
}

/// Total of the period.
pub fn period_sum(daily: &[f64], period: Period, t: Day) -> f64 {
    sum(period_days(daily, period, t))
}

/// Percent change of the period against the span it is compared with (compare_span); None when the
/// history is too short or that span's total is zero.
pub fn period_change(daily: &[f64], period: Period, to: CompareTo, t: Day) -> Option<f64> {
    let span = compare_span(period, to, t);
    if span.0 >= daily.len() as i64 {
        return None;
    }
    let before = sum(span_days(daily, span));
    if before == 0.0 {
        return None;
    }
    Some((period_sum(daily, period, t) - before) / before.abs() * 100.0)
}

/// The total of the span the period is compared with.
pub fn compare_sum(daily: &[f64], period: Period, to: CompareTo, t: Day) -> f64 {
    sum(span_days(daily, compare_span(period, to, t)))
}

/// The month so far, from the 1st (local).
pub fn month_to_date(daily: &[f64], t: Day) -> f64 {
    period_sum(daily, Period::Month, t)
}

// ---------------------------------------------------------------- shared helpers

type Waiter = Box<dyn FnOnce(Result<Rc<dyn Any>, HttpError>)>;

/// One cached call: in flight (waiters) or done (value).
#[derive(Default)]
struct Slot {
    value: RefCell<Option<Rc<dyn Any>>>,
    waiters: RefCell<Vec<Waiter>>,
}

struct CacheEntry {
    at: f64,
    slot: Rc<Slot>,
}

thread_local! {
    static CACHE: RefCell<HashMap<String, CacheEntry>> = RefCell::new(HashMap::new());
}

/// Memoises `start` for `ttl` ms under `key`: calls in the meantime share its result (or wait for
/// it); a failed call is dropped so the next one retries.
pub fn cached<T: Clone + 'static>(
    key: &str,
    ttl: f64,
    start: impl FnOnce(Cb<T>),
    done: impl FnOnce(Result<T, HttpError>) + 'static,
) {
    let now = now_ms();
    let waiter: Waiter =
        Box::new(move |r| done(r.map(|v| v.downcast_ref::<T>().cloned().expect("cached value of another type"))));
    let hit = CACHE.with(|c| c.borrow().get(key).filter(|e| now - e.at < ttl).map(|e| e.slot.clone()));
    if let Some(slot) = hit {
        let value = slot.value.borrow().clone();
        match value {
            Some(v) => waiter(Ok(v)),
            None => slot.waiters.borrow_mut().push(waiter),
        }
        return;
    }
    let slot = Rc::new(Slot::default());
    slot.waiters.borrow_mut().push(waiter);
    CACHE.with(|c| {
        c.borrow_mut().insert(
            key.to_string(),
            CacheEntry {
                at: now,
                slot: slot.clone(),
            },
        )
    });
    let key = key.to_string();
    start(Box::new(move |r: Result<T, HttpError>| {
        let r: Result<Rc<dyn Any>, HttpError> = r.map(|v| Rc::new(v) as Rc<dyn Any>);
        match &r {
            Ok(v) => *slot.value.borrow_mut() = Some(v.clone()),
            Err(_) => CACHE.with(|c| {
                let mut c = c.borrow_mut();
                if c.get(&key).is_some_and(|e| Rc::ptr_eq(&e.slot, &slot)) {
                    c.remove(&key);
                }
            }),
        }
        let waiters = std::mem::take(&mut *slot.waiters.borrow_mut());
        for w in waiters {
            w(r.clone());
        }
    }));
}

/// Drops cached results whose key starts with `prefix` ("" = all), for "Odśwież teraz".
pub fn invalidate(prefix: &str) {
    CACHE.with(|c| c.borrow_mut().retain(|k, _| !k.starts_with(prefix)));
    expire_remote();
}

/// Runs both at once (`Promise.all` of two): `done` gets both results, or the first error.
pub fn join<A: 'static, B: 'static>(
    a: impl FnOnce(Cb<A>),
    b: impl FnOnce(Cb<B>),
    done: impl FnOnce(Result<(A, B), HttpError>) + 'static,
) {
    type Done<A, B> = Box<dyn FnOnce(Result<(A, B), HttpError>)>;
    /// Each result once it came, and `done` until it ran.
    type Joined<A, B> = Rc<RefCell<(Option<A>, Option<B>, Option<Done<A, B>>)>>;
    let state: Joined<A, B> = Rc::new(RefCell::new((None, None, Some(Box::new(done)))));
    fn settle<A, B>(state: &Joined<A, B>, error: Option<HttpError>) {
        let ready = {
            let mut s = state.borrow_mut();
            match error {
                Some(e) => s.2.take().map(|d| (d, Err(e))),
                None if s.0.is_some() && s.1.is_some() => match (s.0.take(), s.1.take(), s.2.take()) {
                    (Some(a), Some(b), Some(d)) => Some((d, Ok((a, b)))),
                    _ => None,
                },
                None => None,
            }
        };
        if let Some((done, r)) = ready {
            done(r);
        }
    }
    let sa = state.clone();
    a(Box::new(move |r| match r {
        Ok(v) => {
            sa.borrow_mut().0 = Some(v);
            settle(&sa, None);
        }
        Err(e) => settle(&sa, Some(e)),
    }));
    let sb = state;
    b(Box::new(move |r| match r {
        Ok(v) => {
            sb.borrow_mut().1 = Some(v);
            settle(&sb, None);
        }
        Err(e) => settle(&sb, Some(e)),
    }));
}

/// Runs every task at once (`Promise.allSettled`): `done` gets each result, in order.
pub fn all_settled<T: 'static>(tasks: Vec<Task<T>>, done: impl FnOnce(Vec<Result<T, HttpError>>) + 'static) {
    let n = tasks.len();
    if n == 0 {
        return done(Vec::new());
    }
    type Done<T> = Box<dyn FnOnce(Vec<Result<T, HttpError>>)>;
    type Results<T> = Rc<RefCell<Vec<Option<Result<T, HttpError>>>>>;
    let results: Results<T> = Rc::new(RefCell::new((0..n).map(|_| None).collect()));
    let left = Rc::new(Cell::new(n));
    let done: Rc<RefCell<Option<Done<T>>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    for (i, task) in tasks.into_iter().enumerate() {
        let (results, left, done) = (results.clone(), left.clone(), done.clone());
        task(Box::new(move |r| {
            results.borrow_mut()[i] = Some(r);
            left.set(left.get() - 1);
            if left.get() == 0
                && let Some(d) = done.borrow_mut().take()
            {
                let all = std::mem::take(&mut *results.borrow_mut());
                d(all
                    .into_iter()
                    .map(|r| r.unwrap_or_else(|| Err(fail("?", 0))))
                    .collect());
            }
        }));
    }
}

/// The local midnight days-1 days ago: the first bucket.
pub fn window_start(days: usize) -> f64 {
    midnight(now_ms()) - (days as f64 - 1.0) * DAY_MS
}

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub at: f64,
    /// Net amount.
    pub amount: f64,
    pub gross: Option<f64>,
}

/// Sums amounts into `days` local-day buckets; entries outside the window are ignored.
pub fn bucket(entries: &[Entry], days: usize, pick: impl Fn(&Entry) -> Option<f64>) -> Vec<f64> {
    let mut out = vec![0.0; days];
    let today = midnight(now_ms());
    for entry in entries {
        let Some(amount) = pick(entry) else { continue };
        if !amount.is_finite() || !entry.at.is_finite() {
            continue;
        }
        let index = days as i64 - 1 - crate::util::js_round((today - midnight(entry.at)) / DAY_MS) as i64;
        if index >= 0 && (index as usize) < days {
            out[index as usize] += amount;
        }
    }
    out
}

/// Net and gross buckets of the entries.
fn revenue(entries: &[Entry], days: usize, currency: &str, gross: bool) -> Revenue {
    Revenue {
        daily: bucket(entries, days, |e| Some(e.amount)),
        gross: gross.then(|| bucket(entries, days, |e| e.gross)),
        currency: currency.to_string(),
    }
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: f64) -> String {
    let total = ms.floor() as i64;
    let days = total.div_euclid(86_400_000);
    let rest = total.rem_euclid(86_400_000);
    let d = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        d.y,
        d.m0 + 1,
        d.d,
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

/// The local date of `ms` as "YYYY-MM-DD".
pub fn ymd(ms: f64) -> String {
    let t = local_time(ms);
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

/// `Date.parse` of an ISO 8601 date or date-time ("2026-11-20", "2026-11-20T15:04:05.123456Z",
/// "…+02:00"); a date-time without a zone is local time, a bare date is UTC (as in JavaScript).
pub fn parse_iso(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next().map_or(Some(1), |p| p.parse().ok())?;
    let days = civil_days(y, m - 1, d);
    let Some(time) = time else {
        return Some(days as f64 * DAY_MS);
    };
    // The zone: Z, ±hh:mm or ±hhmm at the end.
    let (clock, offset_min) = if let Some(c) = time.strip_suffix(['Z', 'z']) {
        (c, Some(0i64))
    } else if let Some(i) = time.rfind(['+', '-']) {
        let zone = &time[i + 1..].replace(':', "");
        let sign = if time.as_bytes()[i] == b'-' { -1 } else { 1 };
        let h: i64 = zone.get(..2)?.parse().ok()?;
        let mm: i64 = zone
            .get(2..)
            .filter(|z| !z.is_empty())
            .map_or(Some(0), |z| z.parse().ok())?;
        (&time[..i], Some(sign * (h * 60 + mm)))
    } else {
        (time, None)
    };
    let mut c = clock.split(':');
    let h: i64 = c.next()?.parse().ok()?;
    let mi: i64 = c.next().map_or(Some(0), |p| p.parse().ok())?;
    let sec: f64 = c.next().map_or(Some(0.0), |p| p.parse().ok())?;
    let wall = days as f64 * DAY_MS + (h * 3600 + mi * 60) as f64 * 1000.0 + (sec * 1000.0).floor();
    match offset_min {
        Some(o) => Some(wall - o as f64 * 60_000.0),
        None => {
            let day = civil_from_days(days);
            let t = SYSTEMTIME {
                wYear: day.y as u16,
                wMonth: (day.m0 + 1) as u16,
                wDay: day.d as u16,
                wHour: h as u16,
                wMinute: mi as u16,
                wSecond: sec as u16,
                ..Default::default()
            };
            Some(from_local(&t))
        }
    }
}

/// JavaScript's `Number(v)` for a JSON value: numbers, numeric strings, NaN otherwise.
pub fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        Value::Null => 0.0,
        Value::Bool(b) => *b as u8 as f64,
        _ => f64::NAN,
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// GETs go through net::remote (max-age, ETag/Last-Modified revalidation, Retry-After, one
/// request in flight per URL); fails with "<name> <status>".
fn get(name: &str, url: &str, headers: &[(&str, &str)], done: impl FnOnce(Result<Value, HttpError>) + 'static) {
    let name = name.to_string();
    remote_get(url, headers, &name.clone(), move |r| {
        done(r.and_then(|res| {
            if !res.ok() {
                return Err(fail(&name, res.status));
            }
            serde_json::from_str(&res.text).map_err(|e| HttpError {
                status: res.status,
                message: format!("{name}: {e}"),
            })
        }))
    });
}

/// Other methods are sent as they are (no cache).
fn post(
    name: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: String,
    done: impl FnOnce(Result<Value, HttpError>) + 'static,
) {
    let name = name.to_string();
    let url = url.to_string();
    let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    rt::spawn(
        move || request("POST", &url, &headers, Some(body.as_bytes()), 15_000),
        move |r| {
            done(r.and_then(|res| {
                if !res.ok() {
                    return Err(fail(&name, res.status));
                }
                serde_json::from_slice(&res.body).map_err(|e| HttpError {
                    status: res.status,
                    message: format!("{name}: {e}"),
                })
            }))
        },
    );
}

// ---------------------------------------------------------------- formatting (pl-PL)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoneyFormat {
    /// Abbreviated from 10 thousand ("12,3 tys. zł").
    Compact,
    /// With the cents.
    Full,
}

/// A currency code Intl accepts (three letters).
fn valid_code(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic())
}

/// The pl-PL symbol (CLDR): the złoty, the euro and the real have their own; others show their code.
fn currency_symbol(code: &str) -> &str {
    match code {
        "PLN" => "zł",
        "EUR" => "€",
        "BRL" => "R$",
        other => other,
    }
}

/// The fraction digits Intl uses for the currency by default (ISO 4217).
fn currency_digits(code: &str) -> usize {
    match code {
        "JPY" | "KRW" | "CLP" | "ISK" | "VND" | "PYG" | "UGX" | "XAF" | "XOF" | "XPF" | "RWF" | "KMF" | "GNF"
        | "DJF" | "VUV" | "BIF" => 0,
        "BHD" | "KWD" | "OMR" | "JOD" | "TND" | "LYD" => 3,
        _ => 2,
    }
}

/// A number the pl-PL way with `min`..`max` fraction digits: halves away from zero, trailing zeros
/// dropped down to `min`, thousands grouped by a non-breaking space from five digits on.
pub fn fmt_decimal(value: f64, min: usize, max: usize) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "NaN".into()
        } else if value > 0.0 {
            "∞".into()
        } else {
            "-∞".into()
        };
    }
    let k = 10f64.powi(max as i32);
    let rounded = (value.abs() * k).round() / k;
    let mut s = pl_number(if value < 0.0 { -rounded } else { rounded }, max);
    if max > min && s.contains(',') {
        let keep = s.find(',').map_or(0, |i| i + 1 + min);
        while s.len() > keep && s.ends_with('0') {
            s.pop();
        }
        if s.ends_with(',') {
            s.pop();
        }
    }
    s
}

/// Intl's pl-PL compact short form with at most one fraction digit: "12,3 tys.", "1,2 mln", "3 mld".
pub fn compact_number(value: f64) -> String {
    const UNITS: [(f64, &str); 4] = [(1e3, "tys."), (1e6, "mln"), (1e9, "mld"), (1e12, "bln")];
    let v = value.abs();
    let Some(mut i) = UNITS.iter().rposition(|(base, _)| v >= *base) else {
        // Below a thousand, unless it rounds up to one.
        if (v * 10.0).round() / 10.0 < 1000.0 {
            return fmt_decimal(value, 0, 1);
        }
        return format!("{}1\u{a0}tys.", if value < 0.0 { "-" } else { "" });
    };
    let mut scaled = (v / UNITS[i].0 * 10.0).round() / 10.0;
    if scaled >= 1000.0 && i + 1 < UNITS.len() {
        i += 1;
        scaled = (v / UNITS[i].0 * 10.0).round() / 10.0;
    }
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    format!("{}\u{a0}{}", fmt_decimal(sign * scaled, 0, 1), UNITS[i].1)
}

/// pl-PL currency text: "compact" abbreviates from 10 thousand ("12,3 tys. zł"), "full" keeps the cents.
pub fn money(amount: f64, currency: &str, format: MoneyFormat) -> String {
    let code = currency.to_uppercase();
    if !valid_code(&code) {
        return format!("{} {code}", pl_number(amount, 2));
    }
    let digits = currency_digits(&code);
    let number = match format {
        MoneyFormat::Full => fmt_decimal(amount, digits, digits),
        MoneyFormat::Compact if amount.abs() >= 10_000.0 => compact_number(amount),
        MoneyFormat::Compact => {
            let max = if amount.abs() < 100.0 { 2 } else { 0 };
            fmt_decimal(amount, digits.min(max), max)
        }
    };
    format!("{number}\u{a0}{}", currency_symbol(&code))
}

/// Fraction digits for a price: none from 1000, 2 from 1, 4 below.
pub fn price_digits(value: f64) -> usize {
    let v = value.abs();
    if v >= 1000.0 {
        0
    } else if v >= 1.0 {
        2
    } else {
        4
    }
}

/// A plain price ("351,13", "64 850").
pub fn price(value: f64, digits: Option<usize>) -> String {
    let d = digits.unwrap_or_else(|| price_digits(value));
    fmt_decimal(value, d, d)
}

/// A price with its currency ("5,78 R$", "351,13 USD"); a plain number when the code is not a currency.
pub fn price_in(value: f64, currency: &str, digits: Option<usize>) -> String {
    let code = currency.to_uppercase();
    if !valid_code(&code) {
        return price(value, digits);
    }
    let d = digits.unwrap_or_else(|| price_digits(value));
    format!("{}\u{a0}{}", fmt_decimal(value, d, d), currency_symbol(&code))
}

/// Whether `text` holds one of `codes` as a word of its own (`\b(401|403)\b`).
fn has_word(text: &str, codes: &[&str]) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    codes.iter().any(|code| {
        text.match_indices(code)
            .any(|(i, _)| !word(text[..i].chars().next_back()) && !word(text[i + code.len()..].chars().next()))
    })
}

/// One short, user-facing line for a failed fetch.
pub fn error_text(error: &HttpError) -> &'static str {
    error_text_of(&error.message)
}

/// `errorText` of a failure's message ("limite de uso" for 429 is "limit użycia").
pub fn error_text_of(text: &str) -> &'static str {
    if has_word(text, &["401", "403"]) {
        "nieprawidłowy klucz"
    } else if has_word(text, &["429"]) {
        "limit użycia"
    } else if has_word(text, &["404"]) {
        "nie znaleziono"
    } else if has_word(text, &["451"]) {
        "zablokowane w regionie"
    } else {
        "brak połączenia"
    }
}

// ---------------------------------------------------------------- revenue providers

const REVENUE_TTL: f64 = 5.0 * 60_000.0;

/// Stripe: GET /v1/balance_transactions. Net = `net` (after fees and refunds) of every non-payout
/// transaction; gross = `amount` of charges/payments and their refunds. Cents.
pub fn stripe_revenue(key: &str, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let k = key.to_string();
    cached(
        &format!("stripe:{days}:{key}"),
        REVENUE_TTL,
        move |cb| {
            let since = (window_start(days) / 1000.0).floor() as i64;
            stripe_page(k, days, since, String::new(), 0, Vec::new(), "usd".into(), cb);
        },
        done,
    );
}

#[allow(clippy::too_many_arguments)]
fn stripe_page(
    key: String,
    days: usize,
    since: i64,
    after: String,
    page: u32,
    mut entries: Vec<Entry>,
    mut currency: String,
    cb: Cb<Revenue>,
) {
    let mut url = format!("https://api.stripe.com/v1/balance_transactions?limit=100&created[gte]={since}");
    if !after.is_empty() {
        url.push_str(&format!("&starting_after={after}"));
    }
    let auth = format!("Bearer {key}");
    get("Stripe", &url, &[("Authorization", &auth)], move |r| {
        let body = match r {
            Ok(b) => b,
            Err(e) => return cb(Err(e)),
        };
        let data = body["data"].as_array().cloned().unwrap_or_default();
        stripe_entries(&data, &mut entries);
        if let Some(c) = data.first().and_then(|t| str_of(t, "currency")) {
            currency = c.to_string();
        }
        let more = body["has_more"].as_bool().unwrap_or(false);
        if !more || data.is_empty() || page + 1 >= 60 {
            return cb(Ok(revenue(&entries, days, &currency, true)));
        }
        let after = data.last().and_then(|t| str_of(t, "id")).unwrap_or("").to_string();
        stripe_page(key, days, since, after, page + 1, entries, currency, cb);
    });
}

fn stripe_entries(data: &[Value], entries: &mut Vec<Entry>) {
    for tx in data {
        let kind = str_of(tx, "type").unwrap_or("");
        if kind.starts_with("payout") {
            continue;
        }
        let sale = matches!(kind, "charge" | "payment" | "refund" | "payment_refund");
        entries.push(Entry {
            at: num(&tx["created"]) * 1000.0,
            amount: num(&tx["net"]) / 100.0,
            gross: Some(if sale { num(&tx["amount"]) / 100.0 } else { 0.0 }),
        });
    }
}

/// The IANA name of the local time zone (Polar buckets by it), from the zones the clocks know; UTC
/// when the Windows zone is not among them.
fn local_iana_zone() -> String {
    use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    unsafe { GetDynamicTimeZoneInformation(&mut info) };
    let name = &info.TimeZoneKeyName;
    let key = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())]);
    crate::native::clocks::ZONE_OPTIONS
        .iter()
        .find(|z| z.windows == Some(key.as_str()))
        .map_or_else(|| "UTC".to_string(), |z| z.value.to_string())
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Polar: GET /v1/metrics/ with interval=day; net_revenue and revenue per period, in cents (USD).
pub fn polar_revenue(token: &str, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let t = token.to_string();
    cached(
        &format!("polar:{days}:{token}"),
        REVENUE_TTL,
        move |cb| {
            let url = format!(
                "https://api.polar.sh/v1/metrics/?start_date={}&end_date={}&interval=day&timezone={}",
                ymd(window_start(days)),
                ymd(now_ms()),
                encode(&local_iana_zone())
            );
            let auth = format!("Bearer {t}");
            get(
                "Polar",
                &url,
                &[("Authorization", &auth), ("Accept", "application/json")],
                move |r| cb(r.map(|body| polar_parse(&body, days))),
            );
        },
        done,
    );
}

fn polar_parse(body: &Value, days: usize) -> Revenue {
    // Period timestamps are midnights in the zone; the date part is read as a local day.
    let entries: Vec<Entry> = body["periods"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|p| {
            let stamp = str_of(p, "timestamp").unwrap_or("");
            let mut d = stamp
                .get(..10)
                .unwrap_or("")
                .split('-')
                .map(|x| x.parse::<i64>().unwrap_or(0));
            let (y, m, day) = (d.next().unwrap_or(1970), d.next().unwrap_or(1), d.next().unwrap_or(1));
            let gross = num(&p["revenue"]) / 100.0;
            let net = match p.get("net_revenue") {
                Some(v) if !v.is_null() => num(v) / 100.0,
                _ => gross,
            };
            Entry {
                at: local_ms(Day::new(y, m - 1, day), 0),
                amount: net,
                gross: Some(gross),
            }
        })
        .collect();
    revenue(&entries, days, "usd", true)
}

/// Lemon Squeezy: GET /v1/orders (JSON:API), newest first, in USD cents. Net = total minus tax and
/// refunds; gross = total_usd.
pub fn lemon_revenue(key: &str, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let k = key.to_string();
    cached(
        &format!("lemon:{days}:{key}"),
        REVENUE_TTL,
        move |cb| {
            let url = "https://api.lemonsqueezy.com/v1/orders?page[size]=100&sort=-created_at".to_string();
            lemon_page(k, days, window_start(days), url, 0, Vec::new(), cb);
        },
        done,
    );
}

fn lemon_page(key: String, days: usize, start: f64, url: String, page: u32, mut entries: Vec<Entry>, cb: Cb<Revenue>) {
    let auth = format!("Bearer {key}");
    get(
        "Lemon Squeezy",
        &url,
        &[("Authorization", &auth), ("Accept", "application/vnd.api+json")],
        move |r| {
            let body = match r {
                Ok(b) => b,
                Err(e) => return cb(Err(e)),
            };
            let older = lemon_entries(&body, start, &mut entries);
            let next = if older {
                None
            } else {
                str_of(&body["links"], "next").map(str::to_string)
            };
            match next {
                Some(next) if page + 1 < 60 => lemon_page(key, days, start, next, page + 1, entries, cb),
                _ => cb(Ok(revenue(&entries, days, "usd", true))),
            }
        },
    );
}

/// The page's paid orders since `start`; true when it reached older ones.
fn lemon_entries(body: &Value, start: f64, entries: &mut Vec<Entry>) -> bool {
    let mut older = false;
    for order in body["data"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
        let a = &order["attributes"];
        let at = str_of(a, "created_at").and_then(parse_iso).unwrap_or(f64::NAN);
        if at < start {
            older = true;
            continue;
        }
        if !matches!(str_of(a, "status"), Some("paid" | "partial_refund" | "refunded")) {
            continue;
        }
        let total = num(&a["total_usd"]);
        entries.push(Entry {
            at,
            amount: (total - num(&a["tax_usd"]) - num(&a["refunded_amount_usd"])) / 100.0,
            gross: Some(total / 100.0),
        });
    }
    older
}

/// Paddle Billing: GET /transactions?status=completed, in the payout currency. Net = earnings
/// (after tax and fee); gross = grand_total.
pub fn paddle_revenue(key: &str, sandbox: bool, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let k = key.to_string();
    cached(
        &format!("paddle:{sandbox}:{days}:{key}"),
        REVENUE_TTL,
        move |cb| {
            let base = if sandbox {
                "https://sandbox-api.paddle.com"
            } else {
                "https://api.paddle.com"
            };
            let url = format!(
                "{base}/transactions?status=completed&per_page=200&order_by=created_at[DESC]&created_at[GTE]={}",
                encode(&iso(window_start(days)))
            );
            paddle_page(k, days, url, 0, Vec::new(), "usd".into(), cb);
        },
        done,
    );
}

fn paddle_page(
    key: String,
    days: usize,
    url: String,
    page: u32,
    mut entries: Vec<Entry>,
    mut currency: String,
    cb: Cb<Revenue>,
) {
    let auth = format!("Bearer {key}");
    get("Paddle", &url, &[("Authorization", &auth)], move |r| {
        let body = match r {
            Ok(b) => b,
            Err(e) => return cb(Err(e)),
        };
        paddle_entries(&body, &mut entries, &mut currency);
        let pagination = &body["meta"]["pagination"];
        let next = if pagination["has_more"].as_bool().unwrap_or(false) {
            str_of(pagination, "next").map(str::to_string)
        } else {
            None
        };
        match next {
            Some(next) if page + 1 < 40 => paddle_page(key, days, next, page + 1, entries, currency, cb),
            _ => cb(Ok(revenue(&entries, days, &currency, true))),
        }
    });
}

fn paddle_entries(body: &Value, entries: &mut Vec<Entry>, currency: &mut String) {
    for tx in body["data"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
        let details = &tx["details"];
        let totals = match details.get("payout_totals") {
            Some(p) if !p.is_null() => p,
            _ => &details["totals"],
        };
        let earnings = &totals["earnings"];
        if earnings.is_null() || totals.get("earnings").is_none() {
            continue;
        }
        if let Some(c) = str_of(totals, "currency_code") {
            *currency = c.to_lowercase();
        }
        let gross = match (&totals["grand_total"], &totals["total"]) {
            (g, _) if !g.is_null() => Some(g),
            (_, t) if !t.is_null() => Some(t),
            _ => None,
        };
        let at = match tx.get("billed_at").and_then(Value::as_str) {
            Some(b) => b,
            None => str_of(tx, "created_at").unwrap_or(""),
        };
        entries.push(Entry {
            at: parse_iso(at).unwrap_or(f64::NAN),
            amount: num(earnings) / 100.0,
            gross: gross.map(|g| num(g) / 100.0),
        });
    }
}

/// Gumroad: GET /v2/sales (view_sales scope), in cents (USD). Net = price minus gumroad_fee; gross = price.
pub fn gumroad_revenue(token: &str, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let t = token.to_string();
    cached(
        &format!("gumroad:{days}:{token}"),
        REVENUE_TTL,
        move |cb| gumroad_page(t, days, String::new(), 0, Vec::new(), cb),
        done,
    );
}

fn gumroad_page(token: String, days: usize, page_key: String, page: u32, mut entries: Vec<Entry>, cb: Cb<Revenue>) {
    let mut url = format!(
        "https://api.gumroad.com/v2/sales?access_token={}&after={}",
        encode(&token),
        ymd(window_start(days) - DAY_MS)
    );
    if !page_key.is_empty() {
        url.push_str(&format!("&page_key={}", encode(&page_key)));
    }
    get("Gumroad", &url, &[], move |r| {
        let body = match r {
            Ok(b) => b,
            Err(e) => return cb(Err(e)),
        };
        if body["success"].as_bool() != Some(true) {
            return cb(Err(fail("Gumroad", 401)));
        }
        gumroad_entries(&body, &mut entries);
        match str_of(&body, "next_page_key").filter(|k| !k.is_empty()) {
            Some(next) if page + 1 < 60 => {
                let next = next.to_string();
                gumroad_page(token, days, next, page + 1, entries, cb)
            }
            _ => cb(Ok(revenue(&entries, days, "usd", true))),
        }
    });
}

fn gumroad_entries(body: &Value, entries: &mut Vec<Entry>) {
    for s in body["sales"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
        if s["refunded"].as_bool() == Some(true) || s["chargedback"].as_bool() == Some(true) {
            continue;
        }
        let price = num(&s["price"]);
        entries.push(Entry {
            at: str_of(s, "created_at").and_then(parse_iso).unwrap_or(f64::NAN),
            amount: (price - num(&s["gumroad_fee"])) / 100.0,
            gross: Some(price / 100.0),
        });
    }
}

const SHOPIFY_QUERY: &str = "query($cursor: String, $q: String) {
      orders(first: 250, after: $cursor, query: $q, sortKey: CREATED_AT) {
        pageInfo { hasNextPage endCursor }
        nodes { createdAt cancelledAt
          totalPriceSet { shopMoney { amount } }
          currentTotalPriceSet { shopMoney { amount currencyCode } }
          currentTotalTaxSet { shopMoney { amount } } }
      }
    }";

/// The shop's host from what was typed ("https://minhaloja.myshopify.com/admin" → "minhaloja.myshopify.com").
pub fn shop_host(domain: &str) -> String {
    let d = domain.trim();
    let d = d
        .strip_prefix("https://")
        .or_else(|| d.strip_prefix("http://"))
        .unwrap_or(d);
    d.split('/').next().unwrap_or("").to_string()
}

/// Shopify Admin GraphQL (read_orders), in the shop currency. Net = current total minus current
/// tax (after refunds and edits); gross = the original total price, tax included.
pub fn shopify_revenue(
    domain: &str,
    token: &str,
    days: usize,
    done: impl FnOnce(Result<Revenue, HttpError>) + 'static,
) {
    let shop = shop_host(domain);
    let t = token.to_string();
    cached(
        &format!("shopify:{shop}:{days}:{token}"),
        REVENUE_TTL,
        {
            let shop = shop.clone();
            move |cb| shopify_page(shop, t, days, Value::Null, 0, Vec::new(), "usd".into(), cb)
        },
        done,
    );
}

#[allow(clippy::too_many_arguments)]
fn shopify_page(
    shop: String,
    token: String,
    days: usize,
    cursor: Value,
    page: u32,
    mut entries: Vec<Entry>,
    mut currency: String,
    cb: Cb<Revenue>,
) {
    let body = json!({
        "query": SHOPIFY_QUERY,
        "variables": { "cursor": cursor, "q": format!("created_at:>='{}'", iso(window_start(days))) }
    })
    .to_string();
    let url = format!("https://{shop}/admin/api/2025-10/graphql.json");
    let header = token.clone();
    post(
        "Shopify",
        &url,
        &[
            ("Content-Type", "application/json"),
            ("X-Shopify-Access-Token", &header),
        ],
        body,
        move |r| {
            let body = match r {
                Ok(b) => b,
                Err(e) => return cb(Err(e)),
            };
            let orders = &body["data"]["orders"];
            if body["data"].is_null() || orders.is_null() {
                return cb(Err(fail("Shopify", 403)));
            }
            shopify_entries(orders, &mut entries, &mut currency);
            let info = &orders["pageInfo"];
            if info["hasNextPage"].as_bool() != Some(true) || page + 1 >= 40 {
                return cb(Ok(revenue(&entries, days, &currency, true)));
            }
            let next = info["endCursor"].clone();
            shopify_page(shop, token, days, next, page + 1, entries, currency, cb);
        },
    );
}

fn shopify_entries(orders: &Value, entries: &mut Vec<Entry>, currency: &mut String) {
    for o in orders["nodes"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
        if !o["cancelledAt"].is_null() {
            continue;
        }
        let current_set = &o["currentTotalPriceSet"]["shopMoney"];
        if let Some(c) = str_of(current_set, "currencyCode") {
            *currency = c.to_lowercase();
        }
        let current = num(&current_set["amount"]);
        let tax = num(&o["currentTotalTaxSet"]["shopMoney"]["amount"]);
        let total = &o["totalPriceSet"]["shopMoney"]["amount"];
        entries.push(Entry {
            at: str_of(o, "createdAt").and_then(parse_iso).unwrap_or(f64::NAN),
            amount: current - tax,
            gross: Some(if total.is_null() { current } else { num(total) }),
        });
    }
}

/// Dodo Payments: GET /payments?status=succeeded; total_amount in cents, in the payment currency (no
/// net/gross split in the list).
pub fn dodo_revenue(key: &str, test: bool, days: usize, done: impl FnOnce(Result<Revenue, HttpError>) + 'static) {
    let k = key.to_string();
    cached(
        &format!("dodo:{test}:{days}:{key}"),
        REVENUE_TTL,
        move |cb| dodo_page(k, test, days, 0, Vec::new(), "usd".into(), cb),
        done,
    );
}

fn dodo_page(
    key: String,
    test: bool,
    days: usize,
    page: u32,
    mut entries: Vec<Entry>,
    mut currency: String,
    cb: Cb<Revenue>,
) {
    let base = if test {
        "https://test.dodopayments.com"
    } else {
        "https://live.dodopayments.com"
    };
    let url = format!(
        "{base}/payments?status=succeeded&page_size=100&page_number={page}&created_at_gte={}",
        encode(&iso(window_start(days)))
    );
    let auth = format!("Bearer {key}");
    get("Dodo", &url, &[("Authorization", &auth)], move |r| {
        let body = match r {
            Ok(b) => b,
            Err(e) => return cb(Err(e)),
        };
        let items = body["items"].as_array().cloned().unwrap_or_default();
        for p in &items {
            if let Some(c) = str_of(p, "currency") {
                currency = c.to_lowercase();
            }
            entries.push(Entry {
                at: str_of(p, "created_at").and_then(parse_iso).unwrap_or(f64::NAN),
                amount: num(&p["total_amount"]) / 100.0,
                gross: None,
            });
        }
        if items.len() < 100 || page + 1 >= 60 {
            return cb(Ok(revenue(&entries, days, &currency, false)));
        }
        dodo_page(key, test, days, page + 1, entries, currency, cb);
    });
}

// ---------------------------------------------------------------- currency

/// How many `to` one `from` buys today: open.er-api.com (keyless, daily; cached 1 h).
pub fn fx_rate(from: &str, to: &str, done: impl FnOnce(Result<f64, HttpError>) + 'static) {
    let f = from.to_uppercase();
    let t = to.to_uppercase();
    if f == t {
        return done(Ok(1.0));
    }
    let url = format!("https://open.er-api.com/v6/latest/{f}");
    cached::<Value>(
        &format!("fx:{f}"),
        60.0 * 60_000.0,
        move |cb| get("Kurs", &url, &[], cb),
        move |r| {
            done(r.and_then(|body| {
                let rate = body["rates"][t.as_str()].as_f64().filter(|r| *r != 0.0 && !r.is_nan());
                match rate {
                    Some(rate) if str_of(&body, "result") == Some("success") => Ok(rate),
                    _ => Err(fail("Kurs", 404)),
                }
            }))
        },
    );
}

/// Quote currencies in minor units (Yahoo: London in pence, Johannesburg in cents, Tel Aviv in agorot).
pub fn minor_unit(code: &str) -> Option<&'static str> {
    match code {
        "GBp" | "GBX" => Some("GBP"),
        "ZAc" => Some("ZAR"),
        "ILA" => Some("ILS"),
        _ => None,
    }
}

/// The quote converted to `target` (price and series) at today's rate. "" or "original" keeps it;
/// on a failed rate the quote comes back unchanged, in its own currency.
pub fn convert_quote(quote: Quote, target: &str, done: impl FnOnce(Quote) + 'static) {
    if target.is_empty() || target == "original" {
        return done(quote);
    }
    let major = minor_unit(&quote.currency);
    let from = major.map_or_else(|| quote.currency.to_uppercase(), str::to_string);
    let to = target.to_uppercase();
    if from == to && major.is_none() {
        return done(quote);
    }
    let divisor = if major.is_some() { 100.0 } else { 1.0 };
    fx_rate(&from, &to.clone(), move |r| match r {
        Ok(rate) => {
            let rate = rate / divisor;
            done(Quote {
                price: quote.price * rate,
                series: quote.series.iter().map(|v| v * rate).collect(),
                reference: quote.reference.map(|r| r * rate),
                currency: to,
                ..quote
            })
        }
        Err(_) => done(quote),
    });
}

/// How the currency tile's change is measured: against the previous ECB fix, 7 or 30 days back,
/// since the chart starts, or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxChange {
    Close,
    D7,
    D30,
    Window,
    None,
}

pub fn as_fx_change(v: &str) -> FxChange {
    match v {
        "7d" => FxChange::D7,
        "30d" => FxChange::D30,
        "window" => FxChange::Window,
        "none" => FxChange::None,
        _ => FxChange::Close,
    }
}

/// Calendar days of history the currency chart shows ("1w", "1m", "3m", "6m", "1y", "5y").
pub fn fx_window_days(window: &str) -> i64 {
    match window {
        "1w" => 7,
        "3m" => 92,
        "6m" => 183,
        "1y" => 365,
        "5y" => 1826,
        _ => 31,
    }
}

/// The ECB fixes of the pair over the last `days` calendar days (Frankfurter), oldest first. Cached
/// per (pair, days) for 15 min: the tile, the chart panel and its comparisons share requests.
pub fn fx_points(from: &str, to: &str, days: i64, done: impl FnOnce(Result<Vec<Point>, HttpError>) + 'static) {
    let f = from.to_uppercase();
    let t = to.to_uppercase();
    let url = format!(
        "https://api.frankfurter.dev/v1/{}..?from={f}&to={t}",
        ymd(now_ms() - days as f64 * DAY_MS)
    );
    let tt = t.clone();
    cached(
        &format!("fxs:{f}:{t}:{days}"),
        15.0 * 60_000.0,
        move |cb| get("Kurs", &url, &[], move |r| cb(r.and_then(|body| fx_parse(&body, &tt)))),
        done,
    );
}

fn fx_parse(body: &Value, to: &str) -> Result<Vec<Point>, HttpError> {
    let mut days: Vec<(&String, &Value)> = body["rates"]
        .as_object()
        .map(|m| m.iter().collect())
        .unwrap_or_default();
    days.sort_by(|a, b| a.0.cmp(b.0));
    let points: Vec<Point> = days
        .into_iter()
        .filter_map(|(day, rates)| {
            let v = rates[to].as_f64()?;
            let mut d = day.split('-').map(|x| x.parse::<i64>().unwrap_or(0));
            let at = local_ms(Day::new(d.next()?, d.next()? - 1, d.next()?), 12);
            v.is_finite().then_some(Point { at, v })
        })
        .collect();
    if points.is_empty() {
        return Err(fail("Kurs", 404));
    }
    Ok(points)
}

/// The pair from Frankfurter (the ECB's daily reference rates, published around 16:00 CET on
/// business days): price, chart and change all come from this one series, so the change is never
/// the gap between two providers.
pub fn fx_series(
    from: &str,
    to: &str,
    window: &str,
    change: FxChange,
    done: impl FnOnce(Result<Quote, HttpError>) + 'static,
) {
    let chart_days = fx_window_days(window);
    let change_days = match change {
        FxChange::D30 => 30,
        FxChange::D7 => 7,
        _ => 0,
    };
    let currency = to.to_uppercase();
    // A week more than either needs, so a span starting on a weekend or holiday still finds a fix.
    fx_points(from, to, chart_days.max(change_days) + 7, move |r| {
        done(r.map(|points| fx_quote(&points, &currency, chart_days, change)))
    });
}

/// Price, change and chart from one dated series (oldest first). `change` picks the comparison: the
/// fix before the latest ("close"), the last fix on or before 7/30 days earlier, the first of the
/// chart ("window") or none (0).
pub fn fx_quote(points: &[Point], currency: &str, chart_days: i64, change: FxChange) -> Quote {
    let Some(last) = points.last().copied() else {
        return Quote {
            currency: currency.to_string(),
            ..Default::default()
        };
    };
    let start = last.at - chart_days as f64 * DAY_MS;
    let shown: Vec<Point> = points.iter().copied().filter(|p| p.at >= start).collect();
    let reference = match change {
        FxChange::Close => (points.len() > 1).then(|| points[points.len() - 2]),
        FxChange::Window => (shown.len() > 1).then(|| shown[0]),
        FxChange::None => None,
        FxChange::D7 | FxChange::D30 => {
            let back = if change == FxChange::D30 { 30.0 } else { 7.0 };
            let since = last.at - back * DAY_MS;
            points.iter().rev().find(|p| p.at <= since).or(points.first()).copied()
        }
    };
    Quote {
        price: last.v,
        change: reference.map_or(0.0, |r| (last.v - r.v) / r.v * 100.0),
        series: shown.iter().map(|p| p.v).collect(),
        currency: currency.to_string(),
        reference: reference.map(|r| r.v),
        reference_at: reference.map(|r| r.at),
        as_of: Some(last.at),
        ..Default::default()
    }
}

/// The pair's fixes over the chart window, for the chart panel.
pub fn fx_history(from: &str, to: &str, window: &str, done: impl FnOnce(Result<History, HttpError>) + 'static) {
    let days = fx_window_days(window);
    let currency = to.to_uppercase();
    fx_points(from, to, days + 7, move |r| {
        done(r.map(|points| {
            let last = points[points.len() - 1];
            History {
                points: points
                    .into_iter()
                    .filter(|p| p.at >= last.at - days as f64 * DAY_MS)
                    .collect(),
                currency,
                as_of: last.at,
                ..Default::default()
            }
        }))
    });
}

/// The same window, shifted back: right before it ("previous") or one year earlier ("year"). The
/// dates are kept as they were (the chart lays both over the same axis).
pub fn fx_history_before(
    from: &str,
    to: &str,
    window: &str,
    shift: CompareTo,
    done: impl FnOnce(Result<History, HttpError>) + 'static,
) {
    let days = fx_window_days(window);
    let back = if shift == CompareTo::Year { 365 } else { days };
    let currency = to.to_uppercase();
    fx_points(from, to, days + back + 7, move |r| {
        done(r.map(|points| {
            let end = points[points.len() - 1].at - back as f64 * DAY_MS;
            History {
                points: points
                    .into_iter()
                    .filter(|p| p.at <= end && p.at >= end - days as f64 * DAY_MS)
                    .collect(),
                currency,
                as_of: end,
                ..Default::default()
            }
        }))
    });
}

// ---------------------------------------------------------------- markets

/// Crypto chart windows (Binance trades every day: 7 days rather than 5 business days).
pub const CRYPTO_WINDOWS: [&str; 7] = ["24h", "7d", "30d", "90d", "180d", "1y", "5y"];

/// Candles for the tile's sparkline: a few dozen points are all 86 px can show.
fn klines(window: &str) -> (&'static str, u32) {
    match window {
        "7d" => ("4h", 42),
        "30d" => ("12h", 60),
        "90d" => ("1d", 90),
        "180d" => ("1d", 180),
        "1y" => ("3d", 122),
        "5y" => ("1w", 261),
        _ => ("1h", 24),
    }
}

/// Candles for the chart panel: one point per 1–2 px of its 300 px plot.
fn klines_history(window: &str) -> (&'static str, u32) {
    match window {
        "7d" => ("1h", 168),
        "30d" => ("4h", 180),
        "90d" => ("12h", 180),
        "180d" => ("1d", 180),
        "1y" => ("1d", 365),
        "5y" => ("1w", 261),
        _ => ("15m", 96),
    }
}

pub fn as_crypto_window(value: &str) -> &'static str {
    CRYPTO_WINDOWS.iter().copied().find(|w| *w == value).unwrap_or("24h")
}

/// The pair's quote asset (the longest known suffix), USDT when none.
pub fn quote_asset_of(pair: &str) -> &'static str {
    const ASSETS: [&str; 10] = [
        "USDT", "USDC", "FDUSD", "BUSD", "BRL", "EUR", "TRY", "BTC", "ETH", "BNB",
    ];
    ASSETS
        .iter()
        .copied()
        .filter(|a| pair.ends_with(a))
        .max_by_key(|a| a.len())
        .unwrap_or("USDT")
}

/// A typed symbol as Binance writes it: upper case, letters and digits only.
pub fn binance_symbol(symbol: &str) -> String {
    symbol
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect()
}

fn klines_points(body: &Value) -> Vec<(f64, f64, f64)> {
    // [openTime, open, high, low, close, …] → (openTime, open, close).
    body.as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|c| (num(&c[0]), num(&c[1]), num(&c[4])))
        .collect()
}

/// Binance public market data for a pair (BTCUSDT): klines over the window; the change is the 24 h
/// ticker's ("24h", against the price 24 h ago), from the first open of the chart window ("window")
/// or none.
pub fn crypto_quote(symbol: &str, window: &str, change: &str, done: impl FnOnce(Result<Quote, HttpError>) + 'static) {
    let s = binance_symbol(symbol);
    let window = as_crypto_window(window);
    let (interval, limit) = klines(window);
    let change = change.to_string();
    cached(
        &format!("binance:{s}:{window}:{change}"),
        60_000.0,
        {
            let s = s.clone();
            move |cb: Cb<Quote>| {
                let ticker = format!("https://api.binance.com/api/v3/ticker/24hr?symbol={s}");
                let candles =
                    format!("https://api.binance.com/api/v3/klines?symbol={s}&interval={interval}&limit={limit}");
                join(
                    move |c| get("Binance", &ticker, &[], c),
                    move |c| get("Binance", &candles, &[], c),
                    move |r| cb(r.map(|(ticker, candles)| crypto_parse(&ticker, &candles, &s, &change))),
                );
            }
        },
        done,
    );
}

fn crypto_parse(ticker: &Value, candles: &Value, pair: &str, change: &str) -> Quote {
    let k = klines_points(candles);
    let last = num(&ticker["lastPrice"]);
    let day = (num(&ticker["openPrice"]), num(&ticker["openTime"]));
    let first = k.first().map_or((f64::NAN, f64::NAN), |c| (c.1, c.0));
    let good = |v: f64| v != 0.0 && !v.is_nan();
    let reference = if change == "none" {
        None
    } else if change == "window" && good(first.0) {
        Some(first)
    } else if good(day.0) {
        Some(day)
    } else {
        None
    };
    let close = num(&ticker["closeTime"]);
    Quote {
        price: last,
        change: reference.map_or(0.0, |(v, _)| (last - v) / v * 100.0),
        series: k.iter().map(|c| c.2).collect(),
        currency: quote_asset_of(pair).to_string(),
        reference: reference.map(|r| r.0),
        reference_at: reference.map(|r| r.1),
        as_of: Some(if good(close) { close } else { now_ms() }),
        ..Default::default()
    }
}

/// The pair's closes over the window (the last one is the running candle: the current price), for the chart panel.
pub fn crypto_history(symbol: &str, window: &str, done: impl FnOnce(Result<History, HttpError>) + 'static) {
    let s = binance_symbol(symbol);
    let window = as_crypto_window(window);
    let (interval, limit) = klines_history(window);
    let url = format!("https://api.binance.com/api/v3/klines?symbol={s}&interval={interval}&limit={limit}");
    cached(
        &format!("binance:{s}:h:{window}"),
        60_000.0,
        move |cb: Cb<History>| {
            get("Binance", &url, &[], move |r| {
                cb(r.and_then(|body| {
                    let points: Vec<Point> = klines_points(&body)
                        .into_iter()
                        .map(|(at, _, v)| Point { at, v })
                        .filter(|p| p.v.is_finite())
                        .collect();
                    if points.is_empty() {
                        return Err(fail("Binance", 404));
                    }
                    Ok(History {
                        points,
                        currency: quote_asset_of(&s).to_string(),
                        as_of: now_ms(),
                        ..Default::default()
                    })
                }))
            })
        },
        done,
    );
}

/// Yahoo's ranges, with the interval each one is read at.
pub const STOCK_RANGES: [(&str, &str); 7] = [
    ("1d", "5m"),
    ("5d", "30m"),
    ("1mo", "60m"),
    ("3mo", "1d"),
    ("6mo", "1d"),
    ("1y", "1d"),
    ("5y", "1wk"),
];

pub fn as_stock_range(value: &str) -> &'static str {
    STOCK_RANGES.iter().find(|(r, _)| *r == value).map_or("1d", |(r, _)| r)
}

fn yahoo_interval(range: &str) -> &'static str {
    STOCK_RANGES.iter().find(|(r, _)| *r == range).map_or("5m", |(_, i)| i)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YahooMeta {
    pub regular_market_price: Option<f64>,
    pub regular_market_time: Option<f64>,
    pub chart_previous_close: Option<f64>,
    pub previous_close: Option<f64>,
    pub currency: Option<String>,
    pub short_name: Option<String>,
    /// The regular session [start, end] in epoch seconds.
    pub regular: Option<(f64, f64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YahooChart {
    pub meta: YahooMeta,
    pub series: Vec<f64>,
    pub points: Vec<Point>,
}

fn yahoo_parse(body: &Value) -> Result<YahooChart, HttpError> {
    let r = &body["chart"]["result"][0];
    if r.is_null() {
        return Err(fail("Yahoo", 404));
    }
    let m = &r["meta"];
    let f = |k: &str| m[k].as_f64();
    let regular = &m["currentTradingPeriod"]["regular"];
    let meta = YahooMeta {
        regular_market_price: f("regularMarketPrice"),
        regular_market_time: f("regularMarketTime"),
        chart_previous_close: f("chartPreviousClose"),
        previous_close: f("previousClose"),
        currency: str_of(m, "currency").map(str::to_string),
        short_name: str_of(m, "shortName").map(str::to_string),
        regular: regular["start"].as_f64().zip(regular["end"].as_f64()),
    };
    let close = r["indicators"]["quote"][0]["close"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default();
    let stamps = r["timestamp"].as_array();
    let mut points = Vec::new();
    for (i, v) in close.iter().enumerate() {
        let at = stamps.and_then(|s| s.get(i)).and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(v) = v.as_f64()
            && at != 0.0
        {
            points.push(Point { at: at * 1000.0, v });
        }
    }
    Ok(YahooChart {
        meta,
        series: close.iter().filter_map(Value::as_f64).collect(),
        points,
    })
}

fn yahoo_chart(ticker: &str, range: &'static str, done: impl FnOnce(Result<YahooChart, HttpError>) + 'static) {
    yahoo_chart_at(ticker, range, yahoo_interval(range), done);
}

/// Yahoo's chart of `ticker` over `range` read at `interval` (Yahoo's own names: "1mo", "1d"…). A
/// range at its usual interval shares the tiles' cache entry ("yahoo:TICKER:range").
pub fn yahoo_chart_at(
    ticker: &str,
    range: &str,
    interval: &str,
    done: impl FnOnce(Result<YahooChart, HttpError>) + 'static,
) {
    // Intraday ranges move by the minute; a day's close moves once a day.
    let ttl = if range == "1d" || range == "5d" {
        60_000.0
    } else {
        10.0 * 60_000.0
    };
    let url = format!(
        "https://query1.finance.yahoo.com/v8/finance/chart/{}?range={range}&interval={interval}",
        encode(ticker),
    );
    let usual = STOCK_RANGES.iter().any(|(r, i)| *r == range && *i == interval);
    let key = if usual {
        format!("yahoo:{ticker}:{range}")
    } else {
        format!("yahoo:{ticker}:{range}:{interval}")
    };
    cached(
        &key,
        ttl,
        move |cb: Cb<YahooChart>| get("Yahoo", &url, &[UA], move |r| cb(r.and_then(|b| yahoo_parse(&b)))),
        done,
    );
}

/// Yahoo Finance chart API (keyless): closes over the range; change against the previous close
/// ("day") or the close before the range ("window").
pub fn stock_quote(
    ticker: &str,
    range: &str,
    window_change: bool,
    done: impl FnOnce(Result<Quote, HttpError>) + 'static,
) {
    let t = ticker.trim().to_uppercase();
    let r = as_stock_range(range);
    let t2 = t.clone();
    yahoo_chart(&t, r, move |res| {
        let chart = match res {
            Ok(c) => c,
            Err(e) => return done(Err(e)),
        };
        let finish = move |chart: YahooChart, prev: Option<f64>| {
            let last = chart
                .meta
                .regular_market_price
                .or_else(|| chart.series.last().copied())
                .unwrap_or(0.0);
            let has_prev = prev.is_some_and(|p| p != 0.0 && !p.is_nan());
            Quote {
                price: last,
                change: if has_prev {
                    (last - prev.unwrap_or(1.0)) / prev.unwrap_or(1.0) * 100.0
                } else {
                    0.0
                },
                reference: prev,
                series: chart.series.clone(),
                currency: chart.meta.currency.clone().unwrap_or_else(|| "USD".into()),
                name: chart.meta.short_name.clone(),
                closed: market_closed(chart.meta.regular, now_ms()),
                ..Default::default()
            }
        };
        if window_change && r != "1d" {
            let prev = chart
                .meta
                .chart_previous_close
                .or_else(|| chart.series.first().copied());
            return done(Ok(finish(chart, prev)));
        }
        if r == "1d" {
            let prev = chart.meta.previous_close.or(chart.meta.chart_previous_close);
            return done(Ok(finish(chart, prev)));
        }
        yahoo_chart(&t2, "1d", move |day| match day {
            Ok(day) => {
                let prev = day.meta.previous_close.or(day.meta.chart_previous_close);
                done(Ok(finish(chart, prev)))
            }
            Err(e) => done(Err(e)),
        });
    });
}

/// The ticker's closes over the range, for the chart panel (same request as the tile's).
pub fn stock_history(ticker: &str, range: &str, done: impl FnOnce(Result<History, HttpError>) + 'static) {
    let t = ticker.trim().to_uppercase();
    yahoo_chart(&t, as_stock_range(range), move |r| {
        done(r.and_then(|chart| {
            let Some(last) = chart.points.last() else {
                return Err(fail("Yahoo", 404));
            };
            Ok(History {
                as_of: chart.meta.regular_market_time.map_or(last.at, |t| t * 1000.0),
                points: chart.points.clone(),
                currency: chart.meta.currency.clone().unwrap_or_else(|| "USD".into()),
                name: chart.meta.short_name.clone(),
                demo: false,
            })
        }))
    });
}

/// Outside the regular session Yahoo reports (epoch seconds); unknown counts as open.
pub fn market_closed(regular: Option<(f64, f64)>, now: f64) -> bool {
    match regular {
        Some((start, end)) if start != 0.0 && end != 0.0 => now < start * 1000.0 || now >= end * 1000.0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NB: &str = "\u{a0}";

    #[test]
    fn calendar_days() {
        assert_eq!(civil_days(1970, 0, 1), 0);
        assert_eq!(civil_from_days(0), Day::new(1970, 0, 1));
        assert_eq!(civil_from_days(civil_days(2026, 10, 26)), Day::new(2026, 10, 26));
        // Day 0 is the last of the month before; months roll over the year.
        assert_eq!(civil_from_days(civil_days(2026, 2, 0)), Day::new(2026, 1, 28));
        assert_eq!(civil_from_days(civil_days(2026, 12, 1)), Day::new(2027, 0, 1));
        assert_eq!(civil_from_days(civil_days(2026, -1, 31)), Day::new(2025, 11, 31));
        assert_eq!(days_in_month(2024, 1), 29);
        assert_eq!(days_in_month(2026, 1), 28);
        assert_eq!(days_in_month(2026, 10), 30);
        assert_eq!(iso(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_795_718_700_123.0), "2026-11-26T18:45:00.123Z");
    }

    #[test]
    fn parses_iso_dates() {
        assert_eq!(parse_iso("1970-01-02"), Some(DAY_MS));
        assert_eq!(parse_iso("2026-11-26T18:45:00Z"), Some(1_795_718_700_000.0));
        assert_eq!(parse_iso("2026-11-26T18:45:00.123456Z"), Some(1_795_718_700_123.0));
        assert_eq!(parse_iso("2026-11-26T20:45:00+02:00"), Some(1_795_718_700_000.0));
        assert_eq!(parse_iso("2026-11-26T13:45:00-0500"), Some(1_795_718_700_000.0));
        assert_eq!(parse_iso("nope"), None);
    }

    #[test]
    fn periods_and_spans() {
        let t = Day::new(2026, 10, 26); // 26 Nov 2026
        assert_eq!(period_span(Period::D30, t), (29, 0));
        assert_eq!(period_span(Period::Month, t), (25, 0));
        // October has 31 days: from 1 Oct (56 days ago) to 31 Oct (26 days ago).
        assert_eq!(period_span(Period::PrevMonth, t), (56, 26));
        assert_eq!(period_length(Period::PrevMonth, t), 31);
        assert_eq!(compare_span(Period::D7, CompareTo::Previous, t), (13, 7));
        // The same 26 days of October.
        assert_eq!(compare_span(Period::Month, CompareTo::Previous, t), (56, 31));
        // September (30 days) before October.
        assert_eq!(compare_span(Period::PrevMonth, CompareTo::Previous, t), (86, 57));
        // The same days a year earlier: 2025 is not a leap year, so 365 days back.
        assert_eq!(compare_span(Period::D30, CompareTo::Year, t), (394, 365));
        assert_eq!(history_days(Period::D30, None, t), 31);
        assert_eq!(history_days(Period::D30, Some(CompareTo::Previous), t), 62);
        assert_eq!(history_days(Period::D30, Some(CompareTo::Year), t), 731);
        assert_eq!(history_days(Period::D365, Some(CompareTo::Previous), t), 731);
        // Month: from the 1st; a 31-day month after a 30-day one compares 30 days at most.
        let end = Day::new(2026, 9, 31);
        assert_eq!(compare_span(Period::Month, CompareTo::Previous, end), (60, 31));
    }

    #[test]
    fn sums_and_changes() {
        let t = Day::new(2026, 10, 26);
        let daily: Vec<f64> = (0..62).map(|i| if i < 31 { 1.0 } else { 2.0 }).collect();
        assert_eq!(period_sum(&daily, Period::D7, t), 14.0);
        assert_eq!(period_sum(&daily, Period::D30, t), 60.0);
        assert_eq!(compare_sum(&daily, Period::D30, CompareTo::Previous, t), 31.0);
        let change = period_change(&daily, Period::D30, CompareTo::Previous, t).unwrap();
        assert!((change - (60.0 - 31.0) / 31.0 * 100.0).abs() < 1e-9);
        // Too short for a year back.
        assert_eq!(period_change(&daily, Period::D30, CompareTo::Year, t), None);
        assert_eq!(month_to_date(&daily, t), 52.0);
        assert!(span_days(&daily, (100, 90)).is_empty());
    }

    #[test]
    fn money_like_intl_pl() {
        assert_eq!(money(3605.4, "usd", MoneyFormat::Compact), format!("3605{NB}USD"));
        assert_eq!(money(12.3, "usd", MoneyFormat::Compact), format!("12,30{NB}USD"));
        assert_eq!(
            money(12_345.0, "pln", MoneyFormat::Compact),
            format!("12,3{NB}tys.{NB}zł")
        );
        assert_eq!(
            money(2_500_000.0, "EUR", MoneyFormat::Compact),
            format!("2,5{NB}mln{NB}€")
        );
        assert_eq!(
            money(12_345.678, "BRL", MoneyFormat::Full),
            format!("12{NB}345,68{NB}R$")
        );
        assert_eq!(money(1234.0, "JPY", MoneyFormat::Full), format!("1234{NB}JPY"));
        assert_eq!(money(-42.5, "usd", MoneyFormat::Compact), format!("-42,50{NB}USD"));
        assert_eq!(money(5.0, "usdt", MoneyFormat::Compact), "5,00 USDT");
        assert_eq!(price(351.134, None), "351,13");
        assert_eq!(price(64_850.4, None), format!("64{NB}850"));
        assert_eq!(price(0.123_456, None), "0,1235");
        assert_eq!(price_in(5.78, "BRL", Some(2)), format!("5,78{NB}R$"));
        assert_eq!(price_in(5.78, "USDT", Some(2)), "5,78");
        assert_eq!(compact_number(999_960.0), format!("1{NB}mln"));
        assert_eq!(compact_number(123.45), "123,5");
        assert_eq!(fmt_decimal(2.5, 0, 0), "3");
        assert_eq!(fmt_decimal(1.10, 0, 2), "1,1");
    }

    #[test]
    fn error_lines() {
        let e = |m: &str| HttpError {
            status: 0,
            message: m.into(),
        };
        assert_eq!(error_text(&e("Stripe 401")), "nieprawidłowy klucz");
        assert_eq!(error_text(&e("Yahoo 404")), "nie znaleziono");
        assert_eq!(error_text(&e("Binance 451")), "zablokowane w regionie");
        assert_eq!(error_text(&e("Kurs 429")), "limit użycia");
        assert_eq!(error_text(&e("x 4041")), "brak połączenia");
        assert_eq!(error_text(&e("connect: timeout")), "brak połączenia");
    }

    #[test]
    fn stripe_and_others_parse() {
        let now = now_ms();
        let today = midnight(now) + 12.0 * 3_600_000.0;
        let data = json!([
            { "id": "txn_1", "type": "charge", "amount": 1000, "net": 941, "created": (today / 1000.0) as i64, "currency": "eur" },
            { "id": "txn_2", "type": "payout", "amount": -5000, "net": -5000, "created": (today / 1000.0) as i64, "currency": "eur" },
            { "id": "txn_3", "type": "stripe_fee", "amount": -100, "net": -100, "created": ((today - DAY_MS) / 1000.0) as i64, "currency": "eur" },
        ]);
        let mut entries = Vec::new();
        stripe_entries(data.as_array().unwrap(), &mut entries);
        assert_eq!(entries.len(), 2);
        let r = revenue(&entries, 3, "eur", true);
        assert_eq!(r.daily, vec![0.0, -1.0, 9.41]);
        assert_eq!(r.gross, Some(vec![0.0, 0.0, 10.0]));

        let polar = json!({ "periods": [
            { "timestamp": format!("{}T00:00:00Z", ymd(now)), "revenue": 2000, "net_revenue": 1800 },
            { "timestamp": format!("{}T00:00:00Z", ymd(now - DAY_MS)), "revenue": 500 },
        ]});
        let r = polar_parse(&polar, 2);
        assert_eq!(r.daily, vec![5.0, 18.0]);
        assert_eq!(r.gross, Some(vec![5.0, 20.0]));

        let lemon = json!({ "data": [
            { "attributes": { "created_at": iso(today), "status": "paid", "total_usd": 1200, "tax_usd": 200, "refunded_amount_usd": 0 } },
            { "attributes": { "created_at": iso(today), "status": "pending", "total_usd": 999, "tax_usd": 0 } },
            { "attributes": { "created_at": iso(today - 40.0 * DAY_MS), "status": "paid", "total_usd": 5, "tax_usd": 0 } },
        ]});
        let mut entries = Vec::new();
        assert!(lemon_entries(&lemon, window_start(31), &mut entries));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].amount, 10.0);

        let paddle = json!({ "data": [
            { "created_at": iso(today), "billed_at": null, "details": {
                "totals": { "earnings": "900", "grand_total": "1100", "currency_code": "EUR" },
                "payout_totals": { "earnings": "850", "grand_total": "1000", "currency_code": "USD" } } },
            { "created_at": iso(today), "details": { "totals": { "earnings": null, "grand_total": "1" } } },
        ]});
        let (mut entries, mut currency) = (Vec::new(), "usd".to_string());
        paddle_entries(&paddle, &mut entries, &mut currency);
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].amount, entries[0].gross), (8.5, Some(10.0)));
        assert_eq!(currency, "usd");

        let gumroad = json!({ "success": true, "sales": [
            { "created_at": iso(today), "price": 1000, "gumroad_fee": 100 },
            { "created_at": iso(today), "price": 1000, "refunded": true },
        ]});
        let mut entries = Vec::new();
        gumroad_entries(&gumroad, &mut entries);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].amount, 9.0);

        let shopify = json!({ "nodes": [
            { "createdAt": iso(today), "cancelledAt": null,
              "totalPriceSet": { "shopMoney": { "amount": "123.00" } },
              "currentTotalPriceSet": { "shopMoney": { "amount": "110.00", "currencyCode": "CAD" } },
              "currentTotalTaxSet": { "shopMoney": { "amount": "10.00" } } },
            { "createdAt": iso(today), "cancelledAt": iso(today),
              "currentTotalPriceSet": { "shopMoney": { "amount": "1", "currencyCode": "CAD" } } },
        ]});
        let (mut entries, mut currency) = (Vec::new(), "usd".to_string());
        shopify_entries(&shopify, &mut entries, &mut currency);
        assert_eq!((entries.len(), currency.as_str()), (1, "cad"));
        assert_eq!((entries[0].amount, entries[0].gross), (100.0, Some(123.0)));
        assert_eq!(
            shop_host(" https://minhaloja.myshopify.com/admin "),
            "minhaloja.myshopify.com"
        );
    }

    #[test]
    fn markets_parse() {
        let fx = json!({ "rates": {
            "2026-11-25": { "BRL": 5.70 },
            "2026-11-20": { "BRL": 5.50 },
            "2026-11-24": { "BRL": 5.60 },
        }});
        let points = fx_parse(&fx, "BRL").unwrap();
        assert_eq!(points.iter().map(|p| p.v).collect::<Vec<_>>(), vec![5.50, 5.60, 5.70]);
        let q = fx_quote(&points, "BRL", 31, FxChange::Close);
        assert_eq!(q.price, 5.70);
        assert_eq!(q.reference, Some(5.60));
        assert!((q.change - (5.70 - 5.60) / 5.60 * 100.0).abs() < 1e-9);
        let q = fx_quote(&points, "BRL", 31, FxChange::D7);
        assert_eq!(q.reference, Some(5.50));
        assert_eq!(fx_quote(&points, "BRL", 31, FxChange::None).change, 0.0);
        assert!(fx_parse(&json!({ "rates": {} }), "BRL").is_err());

        let ticker = json!({ "lastPrice": "65000.00", "openPrice": "64000.00", "openTime": 1000, "closeTime": 2000 });
        let candles = json!([
            [500, "60000.0", "0", "0", "61000.0"],
            [600, "61000.0", "0", "0", "65000.0"]
        ]);
        let q = crypto_parse(&ticker, &candles, "BTCUSDT", "24h");
        assert_eq!(
            (q.price, q.reference, q.currency.as_str()),
            (65_000.0, Some(64_000.0), "USDT")
        );
        assert_eq!(q.series, vec![61_000.0, 65_000.0]);
        let q = crypto_parse(&ticker, &candles, "BTCUSDT", "window");
        assert_eq!(q.reference_at, Some(500.0));
        assert_eq!(quote_asset_of("BTCFDUSD"), "FDUSD");
        assert_eq!(quote_asset_of("ETHBTC"), "BTC");
        assert_eq!(quote_asset_of("XYZ"), "USDT");

        let yahoo = json!({ "chart": { "result": [{
            "meta": { "regularMarketPrice": 351.13, "previousClose": 352.79, "currency": "USD", "shortName": "Apple Inc.",
                      "regularMarketTime": 1_795_718_700, "currentTradingPeriod": { "regular": { "start": 10, "end": 20 } } },
            "timestamp": [1, 2, 3],
            "indicators": { "quote": [{ "close": [350.0, null, 351.13] }] }
        }], "error": null }});
        let c = yahoo_parse(&yahoo).unwrap();
        assert_eq!(c.series, vec![350.0, 351.13]);
        assert_eq!(c.points.len(), 2);
        assert_eq!(c.meta.regular, Some((10.0, 20.0)));
        assert!(market_closed(c.meta.regular, 25_000.0));
        assert!(!market_closed(c.meta.regular, 15_000.0));
        assert!(!market_closed(None, 0.0));
        assert!(yahoo_parse(&json!({ "chart": { "result": null } })).is_err());
    }

    #[test]
    fn cache_shares_and_retries() {
        let calls = Rc::new(Cell::new(0));
        let got = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..2 {
            let (calls, got) = (calls.clone(), got.clone());
            cached::<u32>(
                "test:share",
                60_000.0,
                move |cb| {
                    calls.set(calls.get() + 1);
                    cb(Ok(7));
                },
                move |r| got.borrow_mut().push(r.ok()),
            );
        }
        assert_eq!(calls.get(), 1);
        assert_eq!(*got.borrow(), vec![Some(7), Some(7)]);
        for _ in 0..2 {
            let calls = calls.clone();
            cached::<u32>(
                "test:fail",
                60_000.0,
                move |cb| {
                    calls.set(calls.get() + 1);
                    cb(Err(fail("x", 500)));
                },
                |_| {},
            );
        }
        assert_eq!(calls.get(), 3);
        invalidate("test:");
        let mut pending: Option<Cb<u32>> = None;
        cached::<u32>(
            "test:pending",
            60_000.0,
            |cb| pending = Some(cb),
            |r| assert_eq!(r.ok(), Some(1)),
        );
        invalidate("test:");
        // Dropped from the cache while in flight: the waiter still gets the answer.
        pending.take().unwrap()(Ok(1));
    }

    #[test]
    fn joins_and_settles() {
        let out = Rc::new(RefCell::new(None));
        let o = out.clone();
        join::<u32, &str>(|c| c(Ok(1)), |c| c(Ok("a")), move |r| *o.borrow_mut() = Some(r.ok()));
        assert_eq!(*out.borrow(), Some(Some((1, "a"))));
        let o = out.clone();
        let tasks: Vec<Task<u32>> = vec![Box::new(|c| c(Ok(1))), Box::new(|c| c(Err(fail("x", 404))))];
        all_settled(tasks, move |r| {
            assert!(r[0].is_ok() && r[1].is_err());
            *o.borrow_mut() = None;
        });
        assert_eq!(*out.borrow(), None);
    }

    #[test]
    fn buckets_by_local_day() {
        let today = midnight(now_ms()) + 12.0 * 3_600_000.0;
        let entries = [
            Entry {
                at: today,
                amount: 1.0,
                gross: None,
            },
            Entry {
                at: today - DAY_MS,
                amount: 2.0,
                gross: Some(3.0),
            },
            Entry {
                at: today - 5.0 * DAY_MS,
                amount: 9.0,
                gross: None,
            },
            Entry {
                at: f64::NAN,
                amount: 9.0,
                gross: None,
            },
        ];
        assert_eq!(bucket(&entries, 3, |e| Some(e.amount)), vec![0.0, 2.0, 1.0]);
        assert_eq!(bucket(&entries, 3, |e| e.gross), vec![0.0, 3.0, 0.0]);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore = "network"]
    fn public_endpoints() {
        for url in [
            "https://api.frankfurter.dev/v1/2026-11-01..?from=USD&to=BRL",
            "https://open.er-api.com/v6/latest/USD",
            "https://api.binance.com/api/v3/ticker/24hr?symbol=BTCUSDT",
            "https://query1.finance.yahoo.com/v8/finance/chart/AAPL?range=1d&interval=5m",
        ] {
            let headers = vec![
                ("Accept".to_string(), "application/json".to_string()),
                (UA.0.to_string(), UA.1.to_string()),
            ];
            match request("GET", url, &headers, None, 15_000) {
                Ok(r) => {
                    let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
                    eprintln!(
                        "{url} -> {} {}",
                        r.status,
                        v.to_string().chars().take(160).collect::<String>()
                    );
                }
                Err(e) => eprintln!("{url} -> ERR {e}"),
            }
        }
    }
}
