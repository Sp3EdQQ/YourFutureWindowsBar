//! Port of `src/services/app-color.ts`: the colour the strip under a floating dock paints, so the
//! screen seems to continue under it. It is the bottom edge of the app in front when that app sits
//! on the strip (`touching`); otherwise it is the predominant colour just above the strip
//! (wallpaper and whatever windows are there).
//!
//! Pixels have no change event, but what changes them does:
//! - the app in front changing, moving or resizing (EVENT_SYSTEM_FOREGROUND, the foreground
//!   window's EVENT_OBJECT_LOCATIONCHANGE), or being minimized, restored or cloaked;
//! - the app being retitled (HSHELL_REDRAW: a tab or page switch);
//! - its content scrolling (hooked only while this watches);
//! - the display, the work area or the wallpaper changing.
//!
//! Each burst samples at most every THROTTLE ms, plus once after it ends, when animations settle.
//! What still has no event (video, a page loading at the bottom edge) waits for the slow SAFETY
//! re-check. This runs only while the option is on, re-checked when the settings are saved. Behind
//! a full-screen app nothing runs (each read makes DWM copy the screen back) and the colour is kept
//! for when the dock returns.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::HWND;

use crate::config::on_config_saved;
use crate::native::shell_events::{
    SPI_SETDESKWALLPAPER, SPI_SETWORKAREA, ShellEvent, hshell, on_shell_event, watch_scrolled,
};
use crate::native::win32::{
    Rect, exe_path_of, foreground_window, is_window_visible, monitor_of, screen_pixels, top_window_at, window_class,
    window_pid, window_rect,
};
use crate::rt::{self, TimerId};
use crate::services::poller::{dock_covered, on_dock_covered_change};
use crate::services::windows::foreground_app;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

type Rgb = [u8; 3];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppColor {
    /// "rgb(r,g,b)", or None where the strip stays clear.
    pub color: Option<String>,
    /// The colour is the bottom edge of the app in front, which sits on the strip.
    pub touching: bool,
}

/// Burst sampling rate (what the old fixed timer ran at).
const THROTTLE: u64 = 150;
/// Re-check for changes no event reports (video or a page repainting the app's bottom edge).
const SAFETY: u64 = 30_000;
/// While a popup or flyout holds the colour.
const HELD: u64 = 400;

const DESKTOP_CLASSES: [&str; 3] = ["Progman", "WorkerW", "Shell_TrayWnd"];

type Check = Rc<dyn Fn() -> bool>;
type DockHandle = Rc<dyn Fn() -> Option<HWND>>;

struct Watch {
    dock: DockHandle,
    enabled: Check,
    paused: Check,
}

#[derive(Default)]
struct State {
    current: Option<Rgb>,
    last: Option<Instant>,
    trailing: Option<TimerId>,
    safety: Option<TimerId>,
    events: Option<Unsub>,
    config: Option<Unsub>,
    covered: Option<Unsub>,
}

thread_local! {
    pub static APP_COLOR: Store<AppColor> = Store::default();
    static WATCH: RefCell<Option<Rc<Watch>>> = const { RefCell::new(None) };
    static S: RefCell<State> = RefCell::new(State::default());
}

fn is_desktop(hwnd: HWND) -> bool {
    DESKTOP_CLASSES.contains(&window_class(hwnd).as_str())
}

/// Windows' own flyouts: Start, search, quick settings, notifications, the clock's calendar. They
/// open over the screen for a moment; the strip keeps the colour it had instead of reading them.
fn is_shell_flyout(hwnd: HWND) -> bool {
    let path = exe_path_of(window_pid(hwnd)).to_ascii_lowercase();
    [
        "searchhost",
        "startmenuexperiencehost",
        "searchapp",
        "shellexperiencehost",
        "shellhost",
    ]
    .iter()
    .any(|name| path.ends_with(&format!("\\{name}.exe")))
}

fn shell_flyout_in_front() -> bool {
    foreground_window().is_some_and(is_shell_flyout)
}

/// Most common colour (in 16-step buckets) when it covers `share` of the samples, else the average.
fn predominant(colors: &[Rgb], share: f64) -> Option<Rgb> {
    if colors.is_empty() {
        return None;
    }
    // Buckets in first-seen order: the first of equally large ones wins, as the original's stable sort.
    let mut buckets: Vec<(Rgb, Vec<Rgb>)> = Vec::new();
    for &c in colors {
        let key = c.map(|v| v >> 4);
        match buckets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(c),
            None => buckets.push((key, vec![c])),
        }
    }
    let mut top = &buckets[0].1;
    for (_, list) in &buckets[1..] {
        if list.len() > top.len() {
            top = list;
        }
    }
    let pick: &[Rgb] = if top.len() as f64 / colors.len() as f64 >= share {
        top
    } else {
        colors
    };
    let mean = |i: usize| js_round(pick.iter().map(|c| c[i] as f64).sum::<f64>() / pick.len() as f64) as u8;
    Some([mean(0), mean(1), mean(2)])
}

/// `count` points spread evenly between `left` and `right`, at the middle of each part.
fn spread(left: i32, right: i32, count: usize) -> Vec<f64> {
    (0..count)
        .map(|i| left as f64 + (right - left) as f64 * (i as f64 + 0.5) / count as f64)
        .collect()
}

fn pixels(points: &[(f64, f64)]) -> Vec<Rgb> {
    let rounded: Vec<(i32, i32)> = points
        .iter()
        .map(|&(x, y)| (js_round(x) as i32, js_round(y) as i32))
        .collect();
    screen_pixels(&rounded).into_iter().flatten().collect()
}

fn app_edge(work: &Rect) -> Option<Rgb> {
    let fg = foreground_app()?;
    if !is_window_visible(fg) || is_desktop(fg) {
        return None;
    }
    // A flyout that just closed is still the last window in front; it is not an app to continue.
    if is_shell_flyout(fg) {
        return None;
    }
    let r = window_rect(fg);
    // Only a window that sits on the strip reads as continuing into it.
    if r.bottom < work.bottom - 8 || r.top >= work.bottom {
        return None;
    }
    let left = r.left.max(work.left);
    let right = r.right.min(work.right);
    if right - left < 40 {
        return None;
    }
    // A few px up: windows often end in a 1–2 px frame line of another colour.
    let y = (r.bottom.min(work.bottom) - 6) as f64;
    let points: Vec<(f64, f64)> = spread(left, right, 5).into_iter().map(|x| (x, y)).collect();
    predominant(&pixels(&points), 0.0)
}

fn screen_edge(work: &Rect) -> Option<Rgb> {
    // What sits right above the strip, across the whole width. Where that is mostly the wallpaper
    // (a small window in front of the desktop), the strip stays clear like the desktop itself;
    // otherwise it takes the colour of the windows there.
    let y = (work.bottom - 6) as f64;
    let xs = spread(work.left, work.right, 16);
    let on_desktop: Vec<bool> = xs
        .iter()
        .map(|&x| top_window_at(js_round(x) as i32, js_round(y) as i32).is_none_or(is_desktop))
        .collect();
    if on_desktop.iter().filter(|&&d| d).count() * 2 >= xs.len() {
        return None;
    }
    let points: Vec<(f64, f64)> = xs
        .iter()
        .zip(&on_desktop)
        .filter(|(_, d)| !**d)
        .map(|(&x, _)| (x, y))
        .collect();
    predominant(&pixels(&points), 0.35)
}

fn distance(a: Rgb, b: Rgb) -> u32 {
    (0..3).map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs()).sum()
}

fn clear() {
    S.with(|s| s.borrow_mut().current = None);
    APP_COLOR.with(|a| {
        if a.get().color.is_some() {
            a.set(AppColor::default());
        }
    });
}

fn sample(w: &Watch) {
    let Some(hwnd) = (w.dock)() else { return clear() };
    if !(w.enabled)() {
        return clear();
    }
    if (w.paused)() || shell_flyout_in_front() {
        return;
    }
    let (_, work) = monitor_of(hwnd);
    // Without a reserved strip the rows above it are the dock itself: nothing to read. (The painted
    // strip reaches a few px over the work area on purpose; more means no reservation.)
    if window_rect(hwnd).top < work.bottom - 8 {
        return;
    }
    // On the desktop the strip stays clear and shows the wallpaper, like the Windows taskbar.
    if foreground_app().is_none_or(is_desktop) {
        return clear();
    }
    let edge = app_edge(&work);
    let touching = edge.is_some();
    let next = edge.or_else(|| screen_edge(&work));
    // Ignore tiny changes (video, animations near the edge) so the strip does not flicker.
    let current = S.with(|s| s.borrow().current);
    let was_touching = APP_COLOR.with(|a| a.get().touching);
    if let (Some(n), Some(c)) = (next, current)
        && distance(n, c) < 18
        && touching == was_touching
    {
        return;
    }
    S.with(|s| s.borrow_mut().current = next);
    let color = next.map(|[r, g, b]| format!("rgb({r},{g},{b})"));
    APP_COLOR.with(|a| a.update_if_changed(|a| *a = AppColor { color, touching }));
}

fn watch() -> Option<Rc<Watch>> {
    WATCH.with(|w| w.borrow().clone())
}

fn active(w: &Watch) -> bool {
    (w.enabled)() && !dock_covered()
}

fn clear_timers(s: &mut State) {
    for t in [s.trailing.take(), s.safety.take()].into_iter().flatten() {
        rt::clear(t);
    }
}

fn run() {
    let Some(w) = watch() else { return };
    S.with(|s| clear_timers(&mut s.borrow_mut()));
    if !active(&w) {
        return;
    }
    S.with(|s| s.borrow_mut().last = Some(Instant::now()));
    let held = (w.dock)().is_some() && (w.enabled)() && ((w.paused)() || shell_flyout_in_front());
    sample(&w);
    // A popup of the dock or a shell flyout holds the colour: look again soon after it closes.
    let safety = rt::set_timeout(if held { HELD } else { SAFETY }, run);
    S.with(|s| s.borrow_mut().safety = Some(safety));
}

fn poke() {
    let Some(w) = watch() else { return };
    if !active(&w) {
        return;
    }
    let since = S.with(|s| s.borrow().last.map_or(u64::MAX, |t| t.elapsed().as_millis() as u64));
    let wait = THROTTLE as i64 - since.min(i64::MAX as u64) as i64;
    if wait <= 0 {
        run();
    }
    let trailing = rt::set_timeout(THROTTLE.max(wait.max(0) as u64), run);
    S.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(t) = s.trailing.replace(trailing) {
            rt::clear(t);
        }
    });
}

fn sync() {
    let Some(w) = watch() else { return };
    let events = S.with(|s| {
        let mut s = s.borrow_mut();
        clear_timers(&mut s);
        s.events.take()
    });
    if let Some(off) = events {
        off();
    }
    if !active(&w) {
        if !(w.enabled)() {
            clear();
        }
        return;
    }
    let scrolled = watch_scrolled();
    let shell = on_shell_event(|e| {
        let wake = match e {
            ShellEvent::Foreground { .. }
            | ShellEvent::Scrolled
            | ShellEvent::Moved { .. }
            | ShellEvent::WindowState { .. }
            | ShellEvent::Display => true,
            ShellEvent::Shell { code, hwnd } => {
                *code == hshell::REDRAW && foreground_window().is_some_and(|f| f.0 as isize == *hwnd)
            }
            ShellEvent::Setting { action, .. } => *action == SPI_SETWORKAREA || *action == SPI_SETDESKWALLPAPER,
            _ => false,
        };
        if wake {
            poke();
        }
    });
    S.with(|s| {
        s.borrow_mut().events = Some(Box::new(move || {
            shell();
            scrolled();
        }))
    });
    run();
}

/// Samples while `enabled()` is true. `paused()` holds the colour while the dock's own popups
/// (preview, menu) sit right above the strip and would be read back.
pub fn watch_app_color(
    dock: impl Fn() -> Option<HWND> + 'static,
    enabled: impl Fn() -> bool + 'static,
    paused: impl Fn() -> bool + 'static,
) {
    // Development: `WINDOWSBAR_RS_DEMO_STRIP=rgb(r,g,b)` paints the strip in that colour, no
    // sampling; `first|second` alternates between them every second (to see the wipe).
    #[cfg(debug_assertions)]
    if let Ok(demo) = std::env::var("WINDOWSBAR_RS_DEMO_STRIP") {
        let (first, second) = match demo.split_once('|') {
            Some((a, b)) => (a.to_string(), Some(b.to_string())),
            None => (demo, None),
        };
        let paint = |color: String| {
            APP_COLOR.with(|a| {
                a.set(AppColor {
                    color: Some(color),
                    touching: true,
                })
            })
        };
        paint(first.clone());
        if let Some(second) = second {
            let flip = std::cell::Cell::new(false);
            let _ = rt::set_interval(1000, move || {
                flip.set(!flip.get());
                paint(if flip.get() { second.clone() } else { first.clone() });
            });
        }
        return;
    }
    WATCH.with(|w| {
        *w.borrow_mut() = Some(Rc::new(Watch {
            dock: Rc::new(dock),
            enabled: Rc::new(enabled),
            paused: Rc::new(paused),
        }))
    });
    let (config, covered) = S.with(|s| {
        let mut s = s.borrow_mut();
        (s.config.take(), s.covered.take())
    });
    for off in [config, covered].into_iter().flatten() {
        off();
    }
    let config = on_config_saved(sync);
    let covered = on_dock_covered_change(sync);
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.config = Some(config);
        s.covered = Some(covered);
    });
    sync();
}

/// The strip's colour as the dock paints it ("rgb(r,g,b)"), None where it stays clear. Reads the store.
pub fn app_color() -> Option<String> {
    APP_COLOR.with(|a| a.get().color.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predominant_colours() {
        assert_eq!(predominant(&[], 0.0), None);
        // One bucket holds most: its average.
        let c = [[10, 10, 10], [12, 12, 12], [200, 0, 0]];
        assert_eq!(predominant(&c, 0.35), Some([11, 11, 11]));
        // No bucket holds the share: the average of all.
        let c = [[0, 0, 0], [100, 100, 100], [200, 200, 200]];
        assert_eq!(predominant(&c, 0.5), Some([100, 100, 100]));
        // Equally large buckets: the first seen wins.
        let c = [[0, 0, 0], [255, 255, 255]];
        assert_eq!(predominant(&c, 0.0), Some([0, 0, 0]));
        assert_eq!(distance([10, 20, 30], [13, 18, 30]), 5);
        assert_eq!(spread(0, 100, 4), vec![12.5, 37.5, 62.5, 87.5]);
    }
}
