//! Auto-hide, after opentaskbar's DockAutoHideController. "Smart" (IntelliHide) hides the dock
//! while the window in front overlaps its place and shows it on the desktop and beside windows
//! that leave it room; "always" keeps it hidden until the pointer reaches the screen edge. Either
//! way the pointer on the dock, an open menu or preview, edit mode and the Start menu (or another
//! shell surface in front) keep it shown.
//!
//! The dock slides off its edge (the view's transform, `DockUi::auto_hidden`) and is then cloaked,
//! so the apps beneath take the pointer; meanwhile it reserves no strip (`reserves_space`). The
//! second bar (crate::dock::opposite) hides and comes back with the dock: the pointer on either,
//! or at either's edge, keeps both shown, and a window over either hides both.
//! Nothing tells the dock where the pointer is outside its window, so while auto-hide is on its
//! position is read every 100 ms (one GetCursorPos). The window in front is judged on the shell's
//! foreground and move events, and once a second in case one was missed.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, IsZoomed};

use super::dock_window::DockWindow;
use super::shell_events::{ShellEvent, on_shell_event};
use super::win32::{
    Rect, cursor_pos, foreground_window, frame_bounds, is_cloaked, is_minimized, is_window_visible, key, monitor_of,
    window_class, window_pid, window_rect,
};
use crate::config::{self, AutoHide};
use crate::rt::{self, TimerId};
use crate::services::taskbar_prefs::Edge;

/// How long the dock waits before hiding once nothing keeps it (opentaskbar's AutoHideDelayMs).
pub const HIDE_DELAY_MS: u64 = 400;
/// The slide out takes the view's transform transition; then the window is cloaked.
const CLOAK_AFTER_MS: u64 = 280;
const TICK_MS: u64 = 100;
const OVERLAP_RESCAN: Duration = Duration::from_secs(1);
/// Logical px around the shown dock that still count as on it.
const NEAR_PX: f32 = 6.0;
/// Logical px from the screen edge that bring the hidden dock back.
const EDGE_PX: f32 = 2.0;

/// What decides whether the dock hides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    pub mode: AutoHide,
    /// The pointer on the shown dock (or just around it).
    pub pointer_over: bool,
    /// The pointer at the dock's edge of its screen.
    pub pointer_at_edge: bool,
    /// A menu, preview or flyout of the dock open, edit mode, or Start in front.
    pub locked: bool,
    /// Smart mode: the window in front overlaps the dock's place.
    pub overlap: bool,
}

/// Whether the dock should be hidden now.
pub fn should_hide(i: &Inputs) -> bool {
    if i.mode == AutoHide::Off || i.pointer_over || i.pointer_at_edge || i.locked {
        return false;
    }
    match i.mode {
        AutoHide::Always => true,
        AutoHide::Smart => i.overlap,
        AutoHide::Off => false,
    }
}

/// Whether two rectangles share any area.
pub fn overlaps(a: Rect, b: Rect) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Whether the point is within `margin` px of the rectangle.
pub fn near(r: Rect, (x, y): (i32, i32), margin: i32) -> bool {
    x >= r.left - margin && x < r.right + margin && y >= r.top - margin && y < r.bottom + margin
}

/// Whether the point is on `monitor`, within `px` of its `edge`.
pub fn at_edge(edge: Edge, monitor: Rect, (x, y): (i32, i32), px: i32) -> bool {
    let on = x >= monitor.left && x < monitor.right && y >= monitor.top && y < monitor.bottom;
    on && match edge {
        Edge::Bottom => y >= monitor.bottom - px,
        Edge::Top => y < monitor.top + px,
        Edge::Left => x < monitor.left + px,
        Edge::Right => x >= monitor.right - px,
    }
}

/// How the window in front stands to the dock's place, for `window_overlaps`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Front {
    /// Its visible frame.
    pub frame: Rect,
    pub maximized: bool,
    /// On the dock's monitor.
    pub same_monitor: bool,
    /// Shown: visible, not minimized, not cloaked.
    pub shown: bool,
    /// The desktop or Explorer's taskbar.
    pub shell: bool,
}

/// Smart mode's test: a shown app window on the dock's monitor, maximized or over the dock.
pub fn window_overlaps(front: &Front, dock: Rect) -> bool {
    if !front.shown || front.shell || !front.same_monitor {
        return false;
    }
    front.maximized || overlaps(front.frame, dock)
}

#[derive(Default)]
struct State {
    mode: Option<AutoHide>,
    hidden: bool,
    overlap: bool,
    scanned: Option<Instant>,
    ticker: Option<TimerId>,
    hide_timer: Option<TimerId>,
    cloak_timer: Option<TimerId>,
    listening: bool,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

/// Follows the setting from now on (app.rs calls this once the dock window is attached).
pub fn start() {
    if S.with(|s| std::mem::replace(&mut s.borrow_mut().listening, true)) {
        return;
    }
    std::mem::forget(config::on_config_saved(|| set_mode(config::get(|c| c.auto_hide))));
    std::mem::forget(on_shell_event(|e| {
        if mode() == AutoHide::Off {
            return;
        }
        if matches!(
            e,
            ShellEvent::Foreground { .. } | ShellEvent::Moved { .. } | ShellEvent::WindowState { .. }
        ) {
            rescan();
            evaluate();
        }
    }));
    set_mode(config::get(|c| c.auto_hide));
}

fn mode() -> AutoHide {
    S.with(|s| s.borrow().mode.unwrap_or(AutoHide::Off))
}

/// Whether the dock is hidden by auto-hide now.
pub fn hidden() -> bool {
    S.with(|s| s.borrow().hidden)
}

pub fn set_mode(mode: AutoHide) {
    let before = S.with(|s| s.borrow_mut().mode.replace(mode));
    if before == Some(mode) {
        return;
    }
    if mode == AutoHide::Off {
        S.with(|s| {
            let mut s = s.borrow_mut();
            for t in [s.ticker.take(), s.hide_timer.take()].into_iter().flatten() {
                rt::clear(t);
            }
            s.overlap = false;
        });
        if hidden() {
            reveal();
        }
        return;
    }
    if S.with(|s| s.borrow().ticker.is_none()) {
        let t = rt::set_interval(TICK_MS, tick);
        S.with(|s| s.borrow_mut().ticker = Some(t));
    }
    rescan();
    evaluate();
}

fn tick() {
    let due = S.with(|s| s.borrow().scanned.is_none_or(|t| t.elapsed() >= OVERLAP_RESCAN));
    if due && mode() == AutoHide::Smart {
        rescan();
    }
    evaluate();
}

/// Smart mode: whether the window in front overlaps the dock's place, read now.
fn rescan() {
    let overlap = mode() == AutoHide::Smart && DockWindow::all().iter().any(front_overlaps);
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.overlap = overlap;
        s.scanned = Some(Instant::now());
    });
}

/// The app window in front: Start or a dock popup in front judge the app the user left.
fn front_window() -> Option<windows::Win32::Foundation::HWND> {
    let fg = foreground_window()?;
    let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
    let target = if root.is_invalid() { fg } else { root };
    if window_pid(target) == std::process::id() {
        return crate::services::windows::foreground_app();
    }
    Some(target)
}

fn front_overlaps(dock: &DockWindow) -> bool {
    let Some(w) = front_window() else { return false };
    let hwnd = dock.hwnd();
    let (dock_monitor, _) = monitor_of(hwnd);
    let (monitor, _) = monitor_of(w);
    let front = Front {
        frame: frame_bounds(w).unwrap_or_else(|| window_rect(w)),
        maximized: unsafe { IsZoomed(w).as_bool() },
        same_monitor: monitor == dock_monitor,
        shown: is_window_visible(w) && !is_minimized(w) && !is_cloaked(w) && key(w) != key(hwnd),
        shell: matches!(
            window_class(w).as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ),
    };
    window_overlaps(&front, window_rect(hwnd))
}

/// Something of the dock is in use, or the shell's Start is open: the dock stays.
fn locked() -> bool {
    crate::dock::dock_ui().editing
        || crate::menu::popup_open()
        || !crate::dock::widget_drag().source.is_empty()
        || super::dock_window::shell_surface_in_front()
}

fn inputs(bars: &[DockWindow]) -> Inputs {
    let p = cursor_pos();
    let hidden = hidden();
    let over = |dock: &DockWindow| {
        let scale = dock.scale();
        near(window_rect(dock.hwnd()), p, (NEAR_PX * scale).round() as i32)
    };
    let at = |dock: &DockWindow| {
        let (monitor, _) = monitor_of(dock.hwnd());
        at_edge(
            dock.edge(),
            monitor,
            p,
            (EDGE_PX * dock.scale()).round().max(2.0) as i32,
        )
    };
    Inputs {
        mode: mode(),
        // Hidden, only the edge brings it back: the dock's place is the apps' then.
        pointer_over: !hidden && bars.iter().any(over),
        pointer_at_edge: bars.iter().any(at),
        locked: locked(),
        overlap: S.with(|s| s.borrow().overlap),
    }
}

/// Hides after the delay, or shows at once, as the inputs say.
pub fn evaluate() {
    if mode() == AutoHide::Off {
        return;
    }
    if DockWindow::current().is_none() {
        return;
    }
    if should_hide(&inputs(&DockWindow::all())) {
        if hidden() || S.with(|s| s.borrow().hide_timer.is_some()) {
            return;
        }
        let t = rt::set_timeout(HIDE_DELAY_MS, || {
            S.with(|s| s.borrow_mut().hide_timer = None);
            if DockWindow::current().is_some() && !hidden() && should_hide(&inputs(&DockWindow::all())) {
                hide();
            }
        });
        S.with(|s| s.borrow_mut().hide_timer = Some(t));
    } else {
        S.with(|s| {
            if let Some(t) = s.borrow_mut().hide_timer.take() {
                rt::clear(t);
            }
        });
        if hidden() {
            reveal();
        }
    }
}

fn hide() {
    S.with(|s| s.borrow_mut().hidden = true);
    crate::dock::set_dock_ui(|u| u.auto_hidden = true);
    let t = rt::set_timeout(CLOAK_AFTER_MS, move || {
        S.with(|s| s.borrow_mut().cloak_timer = None);
        if hidden() {
            for d in DockWindow::all() {
                d.set_auto_cloak(true);
            }
        }
    });
    S.with(|s| s.borrow_mut().cloak_timer = Some(t));
}

fn reveal() {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.hidden = false;
        if let Some(t) = s.cloak_timer.take() {
            rt::clear(t);
        }
    });
    for d in DockWindow::all() {
        d.set_auto_cloak(false);
    }
    crate::dock::set_dock_ui(|u| u.auto_hidden = false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn inputs(mode: AutoHide) -> Inputs {
        Inputs {
            mode,
            pointer_over: false,
            pointer_at_edge: false,
            locked: false,
            overlap: false,
        }
    }

    #[test]
    fn off_never_hides() {
        let i = Inputs {
            overlap: true,
            ..inputs(AutoHide::Off)
        };
        assert!(!should_hide(&i));
    }

    #[test]
    fn always_hides_until_the_pointer_or_a_menu_keeps_it() {
        assert!(should_hide(&inputs(AutoHide::Always)));
        for keep in [
            Inputs {
                pointer_over: true,
                ..inputs(AutoHide::Always)
            },
            Inputs {
                pointer_at_edge: true,
                ..inputs(AutoHide::Always)
            },
            Inputs {
                locked: true,
                ..inputs(AutoHide::Always)
            },
        ] {
            assert!(!should_hide(&keep));
        }
    }

    #[test]
    fn smart_hides_only_over_a_window() {
        assert!(!should_hide(&inputs(AutoHide::Smart)));
        let over = Inputs {
            overlap: true,
            ..inputs(AutoHide::Smart)
        };
        assert!(should_hide(&over));
        assert!(!should_hide(&Inputs {
            pointer_at_edge: true,
            ..over
        }));
        assert!(!should_hide(&Inputs { locked: true, ..over }));
    }

    #[test]
    fn edges_and_rectangles() {
        let screen = rect(0, 0, 1920, 1080);
        assert!(at_edge(Edge::Bottom, screen, (900, 1079), 2));
        assert!(!at_edge(Edge::Bottom, screen, (900, 1070), 2));
        assert!(at_edge(Edge::Left, screen, (0, 500), 2));
        assert!(at_edge(Edge::Right, screen, (1919, 500), 2));
        assert!(!at_edge(Edge::Right, screen, (1919, 1200), 2));
        // A second screen to the right: its left edge is not the first one's right edge.
        let second = rect(1920, 0, 3840, 1080);
        assert!(!at_edge(Edge::Right, second, (1919, 500), 2));
        let dock = rect(700, 1010, 1220, 1072);
        assert!(near(dock, (699, 1009), 6));
        assert!(!near(dock, (690, 1000), 6));
        assert!(overlaps(rect(600, 500, 1300, 1020), dock));
        assert!(!overlaps(rect(600, 500, 1300, 1010), dock));
    }

    #[test]
    fn smart_judges_the_window_in_front() {
        let dock = rect(700, 1010, 1220, 1072);
        let front = Front {
            frame: rect(100, 100, 900, 700),
            maximized: false,
            same_monitor: true,
            shown: true,
            shell: false,
        };
        // Beside the dock: it stays.
        assert!(!window_overlaps(&front, dock));
        // Dragged down over it, or maximized: it hides.
        assert!(window_overlaps(
            &Front {
                frame: rect(100, 600, 900, 1040),
                ..front
            },
            dock
        ));
        assert!(window_overlaps(
            &Front {
                maximized: true,
                ..front
            },
            dock
        ));
        // Maximized on another screen, minimized, or the desktop: it stays.
        for f in [
            Front {
                maximized: true,
                same_monitor: false,
                ..front
            },
            Front {
                maximized: true,
                shown: false,
                ..front
            },
            Front {
                frame: rect(0, 0, 1920, 1080),
                shell: true,
                ..front
            },
        ] {
            assert!(!window_overlaps(&f, dock));
        }
    }
}
