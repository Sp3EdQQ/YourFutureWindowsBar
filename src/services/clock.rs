//! Port of `src/services/clock.ts`: one clock for the whole dock, like the taskbar clock. Explorer
//! keeps a single timer armed for the next moment the time it shows changes, not one interval per
//! thing that shows the time.
//!
//! Subscribers say when they next need to wake; the service keeps one timer armed for the earliest,
//! calls every due subscriber in the same turn and stops when nobody is subscribed. While the dock
//! is covered by a full-screen app the wakes rest (unless a subscriber asks otherwise); each catches
//! up once when it returns. A wall-clock jump (time set, resume) re-syncs everyone.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::rt;
use crate::services::poller::{dock_covered, on_dock_covered_change};
use crate::util::Unsub;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockUnit {
    Second,
    Minute,
    Hour,
    Day,
}

/// When to wake next (epoch ms) from `now`, or None to sleep until `update()`. `covered`: the
/// dock is behind a full-screen app.
pub type NextWake = Rc<dyn Fn(f64, bool) -> Option<f64>>;

/// Landing just after the boundary, so the time read in the callback already shows the new value.
const SLACK: f64 = 15.0;
/// A wall clock that moved this far from the monotonic one was set (or the PC slept).
const JUMP: f64 = 2_000.0;

/// `Date.now()`.
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

struct Sub {
    id: u64,
    next: NextWake,
    fire: Rc<dyn Fn(f64)>,
    at: Option<f64>,
    last: f64,
}

#[derive(Default)]
struct Clock {
    subs: Vec<Sub>,
    next_id: u64,
    timer: Option<rt::TimerId>,
    armed_for: Option<f64>,
    /// Wall clock minus monotonic clock, to notice jumps.
    offset: f64,
    origin: Option<Instant>,
    off_events: Option<(Unsub, Unsub)>,
    wakes: u64,
    fires: u64,
}

thread_local! {
    static CLOCK: RefCell<Clock> = RefCell::new(Clock::default());
}

fn monotonic() -> f64 {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        let origin = *c.origin.get_or_insert_with(Instant::now);
        origin.elapsed().as_secs_f64() * 1000.0
    })
}

/// The next local `unit` boundary after `now` (local midnight for Day, DST-safe).
pub fn next_boundary(unit: ClockUnit, now: f64) -> f64 {
    match unit {
        ClockUnit::Second => (now / 1000.0).floor() * 1000.0 + 1000.0,
        // Every zone offset is whole minutes, so local and UTC minutes start together.
        ClockUnit::Minute => (now / 60_000.0).floor() * 60_000.0 + 60_000.0,
        ClockUnit::Hour => crate::services::clock::local::next_hour(now),
        ClockUnit::Day => crate::services::clock::local::next_midnight(now),
    }
}

/// Wakes on each local `unit` boundary while the dock is visible.
pub fn every(unit: ClockUnit) -> NextWake {
    Rc::new(move |now, covered| if covered { None } else { Some(next_boundary(unit, now)) })
}

/// Local-time boundaries through the system's time zone rules.
pub mod local {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
    };

    const EPOCH_DIFF_MS: f64 = 11_644_473_600_000.0;

    fn to_ft(ms: f64) -> FILETIME {
        let t = ((ms + EPOCH_DIFF_MS) * 10_000.0) as u64;
        FILETIME {
            dwLowDateTime: t as u32,
            dwHighDateTime: (t >> 32) as u32,
        }
    }
    fn from_ft(f: FILETIME) -> f64 {
        let t = ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        t as f64 / 10_000.0 - EPOCH_DIFF_MS
    }

    /// Epoch ms → local SYSTEMTIME.
    pub fn local_time(ms: f64) -> SYSTEMTIME {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        unsafe {
            let _ = FileTimeToSystemTime(&to_ft(ms), &mut utc);
            let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
        }
        local
    }

    /// Local SYSTEMTIME → epoch ms.
    pub fn from_local(t: &SYSTEMTIME) -> f64 {
        let mut utc = SYSTEMTIME::default();
        let mut ft = FILETIME::default();
        unsafe {
            let _ = TzSpecificLocalTimeToSystemTime(None, t, &mut utc);
            let _ = SystemTimeToFileTime(&utc, &mut ft);
        }
        from_ft(ft)
    }

    pub fn next_hour(now: f64) -> f64 {
        let mut t = local_time(now);
        t.wMinute = 0;
        t.wSecond = 0;
        t.wMilliseconds = 0;
        from_local(&t) + 3_600_000.0
    }

    pub fn next_midnight(now: f64) -> f64 {
        // Midnight today, then a day on (+25 h and back to midnight survives DST changes).
        let mut t = local_time(now);
        t.wHour = 0;
        t.wMinute = 0;
        t.wSecond = 0;
        t.wMilliseconds = 0;
        let today = from_local(&t);
        let mut next = local_time(today + 25.0 * 3_600_000.0);
        next.wHour = 0;
        next.wMinute = 0;
        next.wSecond = 0;
        next.wMilliseconds = 0;
        from_local(&next)
    }
}

fn call(id: u64, now: f64) {
    let fire = CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        c.fires += 1;
        let sub = c.subs.iter_mut().find(|s| s.id == id)?;
        sub.last = now;
        Some(sub.fire.clone())
    });
    if let Some(fire) = fire {
        rt::guard("clock", || fire(now));
    }
}

fn plan(id: u64, now: f64) {
    let next = CLOCK.with(|c| c.borrow().subs.iter().find(|s| s.id == id).map(|s| s.next.clone()));
    let Some(next) = next else { return };
    let at = rt::guard("clock", || next(now, dock_covered())).flatten();
    CLOCK.with(|c| {
        if let Some(s) = c.borrow_mut().subs.iter_mut().find(|s| s.id == id) {
            s.at = at;
        }
    });
}

fn arm() {
    let (earliest, armed, has_timer) = CLOCK.with(|c| {
        let c = c.borrow();
        let e = c.subs.iter().filter_map(|s| s.at).fold(f64::INFINITY, f64::min);
        (e, c.armed_for, c.timer.is_some())
    });
    if Some(earliest) == armed && has_timer {
        return;
    }
    let old = CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        c.armed_for = Some(earliest);
        c.timer.take()
    });
    if let Some(t) = old {
        rt::clear(t);
    }
    if earliest.is_infinite() {
        return;
    }
    let wait = ((earliest - now_ms()).max(0.0) + SLACK) as u64;
    let t = rt::set_timeout(wait, wake);
    CLOCK.with(|c| c.borrow_mut().timer = Some(t));
}

/// The wall clock jumped against the monotonic one: time was set, or the PC slept.
fn jumped() -> bool {
    let next = now_ms() - monotonic();
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        let moved = (next - c.offset).abs() > JUMP;
        c.offset = next;
        moved
    })
}

fn ids() -> Vec<u64> {
    CLOCK.with(|c| c.borrow().subs.iter().map(|s| s.id).collect())
}

fn alive(id: u64) -> bool {
    CLOCK.with(|c| c.borrow().subs.iter().any(|s| s.id == id))
}

fn wake() {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        c.timer = None;
        c.armed_for = None;
        c.wakes += 1;
    });
    if jumped() {
        return resync(true);
    }
    let now = now_ms();
    let due: Vec<u64> = CLOCK.with(|c| {
        c.borrow()
            .subs
            .iter()
            .filter(|s| s.at.is_some_and(|a| a <= now))
            .map(|s| s.id)
            .collect()
    });
    for &id in &due {
        call(id, now);
    }
    for &id in &due {
        if alive(id) {
            plan(id, now);
        }
    }
    arm();
}

/// Re-plans everyone; `all` also fires them (the time they show may be wrong after a jump).
fn resync(all: bool) {
    let now = now_ms();
    let covered = dock_covered();
    for id in ids() {
        if all && !covered && alive(id) {
            call(id, now);
        }
        if alive(id) {
            plan(id, now);
        }
    }
    arm();
}

fn listen() -> (Unsub, Unsub) {
    let cover = on_dock_covered_change(|| {
        let now = now_ms();
        if !dock_covered() {
            // Back in front: whoever had a wake due while resting catches up once.
            for id in ids() {
                let probe = CLOCK.with(|c| {
                    c.borrow()
                        .subs
                        .iter()
                        .find(|s| s.id == id)
                        .map(|s| (s.next.clone(), s.last))
                });
                if let Some((next, last)) = probe
                    && rt::guard("clock", || next(last, false))
                        .flatten()
                        .is_some_and(|due| due <= now)
                    && alive(id)
                {
                    call(id, now);
                }
            }
        }
        resync(false);
    });
    let shell = on_shell_event(|e| {
        // Resume, monitors waking, time or zone set: re-check against the monotonic clock.
        if matches!(
            e,
            ShellEvent::Power
                | ShellEvent::Display
                | ShellEvent::Setting { .. }
                | ShellEvent::Time
                | ShellEvent::Resume
        ) && jumped()
        {
            resync(true);
        }
    });
    (cover, shell)
}

/// A subscription: `update` re-reads its `next`, `cancel` ends it.
#[derive(Clone)]
pub struct ClockSubscription {
    id: u64,
    done: Rc<Cell<bool>>,
}

impl ClockSubscription {
    /// Re-reads `next` (the state it depends on changed).
    pub fn update(&self) {
        if !alive(self.id) {
            return;
        }
        plan(self.id, now_ms());
        arm();
    }

    pub fn cancel(&self) {
        if self.done.replace(true) {
            return;
        }
        let empty = CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            c.subs.retain(|s| s.id != self.id);
            c.subs.is_empty()
        });
        if empty && let Some((a, b)) = CLOCK.with(|c| c.borrow_mut().off_events.take()) {
            a();
            b();
        }
        arm();
    }
}

/// Subscribes `fire` to the shared clock; it runs whenever `next` comes due.
pub fn on_clock(next: NextWake, fire: impl Fn(f64) + 'static) -> ClockSubscription {
    let now = now_ms();
    let first = CLOCK.with(|c| c.borrow().subs.is_empty());
    if first {
        let off = now - monotonic();
        CLOCK.with(|c| c.borrow_mut().offset = off);
        let events = listen();
        CLOCK.with(|c| c.borrow_mut().off_events = Some(events));
    }
    let id = CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        c.next_id += 1;
        let id = c.next_id;
        c.subs.push(Sub {
            id,
            next,
            fire: Rc::new(fire),
            at: None,
            last: now,
        });
        id
    });
    plan(id, now);
    arm();
    ClockSubscription {
        id,
        done: Rc::new(Cell::new(false)),
    }
}

/// Timer wakes and subscriber calls since start (for benchmarks).
pub fn clock_stats() -> (u64, u64, usize) {
    CLOCK.with(|c| {
        let c = c.borrow();
        (c.wakes, c.fires, c.subs.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries() {
        assert_eq!(next_boundary(ClockUnit::Second, 1_500.0), 2_000.0);
        assert_eq!(next_boundary(ClockUnit::Minute, 61_000.0), 120_000.0);
        let now = now_ms();
        let h = next_boundary(ClockUnit::Hour, now);
        assert!(h > now && h - now <= 3_600_000.0);
        let d = next_boundary(ClockUnit::Day, now);
        assert!(d > now && d - now <= 25.0 * 3_600_000.0);
    }
}
