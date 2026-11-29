//! Port of `src/native/dock-window.ts`: the native side of the dock window. Reserves the strip as
//! an AppBar (the window then covers it), or sizes a free dock to its content at the edge of its
//! monitor, optionally hides the Windows taskbar (and brings it back however the dock ends: a
//! watchdog process restores it if the dock is killed), and steps out of the way of full-screen
//! apps.
//!
//! The original started its watchdog as a PowerShell script through WMI; this port starts itself
//! (`--restore-taskbar`), which does the same without a script host.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DWMWA_EXCLUDED_FROM_PEEK, DwmSetWindowAttribute};

use super::shell_events::{ShellEvent, on_shell_event};
use super::win32::{
    ABS_AUTOHIDE, SW_HIDE, SW_SHOWNA, activate_window, cursor_pos, exe_path_of, explorer_tray, foreground_window,
    from_key, fullscreen_app_active, is_minimized, is_window_visible, key, key_held, monitor_of, popup_menu_visible,
    raise_topmost, set_taskbar_state, show_window, show_window_async, taskbar_state, window_class, window_pid,
    window_rect,
};
use crate::config::config_dir;
use crate::rt;
use crate::services::poller::set_dock_covered;
use crate::services::taskbar_prefs::{Align, Edge};
use crate::ui::window::{AppBarEdge, Window};
use crate::util::Unsub;

/// Hides the window through DWM (DWMWA_CLOAK) or shows it again: not drawn, no pointer input, but
/// it keeps its place in the z-order and its AppBar.
fn cloak(hwnd: HWND, on: bool) {
    let v = BOOL(on as i32);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &v as *const BOOL as *const c_void, 4);
    }
}

/// Stays visible while a window is peeked from the preview, like the real taskbar.
fn exclude_from_peek(hwnd: HWND) {
    let v = BOOL(1);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &v as *const BOOL as *const c_void, 4);
    }
}

thread_local! {
    static SHELL_HOSTS: RefCell<HashMap<u32, bool>> = RefCell::new(HashMap::new());
    /// The full-screen app each bar (by window) last gave way to, kept while the dock's own
    /// windows or the shell's are in front of it (`over_fullscreen`).
    static BEHIND: RefCell<HashMap<isize, isize>> = RefCell::new(HashMap::new());
}

/// Whether two windows are on the same monitor.
fn same_screen(a: HWND, b: HWND) -> bool {
    let (a, _) = monitor_of(a);
    let (b, _) = monitor_of(b);
    a.left == b.left && a.top == b.top
}

/// Whether a full-screen app owns `bar`'s screen now (`shell_fs`: Explorer's ABN_FULLSCREENAPP,
/// which does not say which monitor, so only a window in front on `bar`'s screen counts): the
/// window in front, unless it is one of the dock's own or a shell surface (Start, Search, a
/// flyout, Task View). The app is noted for `over_fullscreen`; while the dock's windows or the
/// shell's are in front of it, the app noted before stays noted.
pub(crate) fn fullscreen_in_front(bar: HWND, shell_fs: bool) -> bool {
    let fg = foreground_window();
    if fg.is_some_and(|w| window_pid(w) == std::process::id()) || shell_surface_in_front() {
        return false;
    }
    let app = (shell_fs && fg.is_some_and(|w| same_screen(w, bar))) || fullscreen_app_active(Some(bar));
    BEHIND.with(|b| {
        let mut b = b.borrow_mut();
        match fg.filter(|_| app) {
            Some(w) => b.insert(key(bar), key(w)),
            None => b.remove(&key(bar)),
        }
    });
    app
}

/// The full-screen app noted behind `bar`, while it is still up.
fn app_behind(bar: HWND) -> Option<HWND> {
    let app = from_key(BEHIND.with(|b| b.borrow().get(&key(bar)).copied())?);
    (is_window_visible(app) && !is_minimized(app)).then_some(app)
}

/// Whether `hwnd` (a bar or a popup) is over a full-screen app (a game) that the bar of its screen
/// gave way to, the app still up behind it. There the app takes the foreground back whenever the
/// dock leaves it, and covers the dock and its popups (many games raise themselves when activated):
/// a press there takes the foreground (`press_takes_foreground`), as on Explorer's taskbar, and a
/// popup opening there takes it too (`crate::menu::activate_popup`).
pub fn over_fullscreen(hwnd: HWND) -> bool {
    BEHIND
        .with(|b| b.borrow().keys().copied().collect::<Vec<_>>())
        .into_iter()
        .any(|bar| same_screen(from_key(bar), hwnd) && app_behind(from_key(bar)).is_some())
}

/// Whether a press on `hwnd`, a window that takes no activation, takes the foreground
/// (`crate::ui::window::set_press_activates`): over a full-screen app. The bars are judged again
/// once the buttons are up, so a press that opened nothing gives the foreground back to the app.
pub fn press_takes_foreground(hwnd: HWND) -> bool {
    let on = over_fullscreen(hwnd);
    if on {
        recheck_after_press();
    }
    on
}

/// A mouse button is down in the input handled so far (not the async state: a release still
/// queued counts as down).
fn buttons_held() -> bool {
    [0x01, 0x02, 0x04].into_iter().any(key_held)
}

/// After the shell's flyouts had their moment to take the foreground (`toggle_flyout`).
fn recheck_after_press() {
    rt::set_timeout(600, || {
        if buttons_held() {
            return recheck_after_press();
        }
        for d in DockWindow::all() {
            d.check_fullscreen();
        }
    });
}

/// `bar` took the foreground for a press over a full-screen app: once the press is over and no
/// popup (or Win32 menu) holds it, the app gets the foreground back and the bar gives way to it
/// again, as when the Start menu closes over it. True when it was handed back.
pub(crate) fn give_back_foreground(bar: HWND) -> bool {
    if foreground_window() != Some(bar) || crate::menu::popup_open() || buttons_held() || popup_menu_visible() {
        return false;
    }
    let Some(app) = app_behind(bar) else { return false };
    activate_window(app);
    true
}

/// Whether the window in front is part of the shell (Start, Search, a flyout, Task View).
pub(crate) fn shell_surface_in_front() -> bool {
    let Some(fg) = foreground_window() else { return false };
    if matches!(
        window_class(fg).as_str(),
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame"
    ) {
        return true;
    }
    let pid = window_pid(fg);
    if let Some(h) = SHELL_HOSTS.with(|s| s.borrow().get(&pid).copied()) {
        return h;
    }
    let exe = exe_path_of(pid).to_ascii_lowercase();
    let host = [
        "startmenuexperiencehost.exe",
        "searchhost.exe",
        "searchapp.exe",
        "shellexperiencehost.exe",
        "shellhost.exe",
    ]
    .iter()
    .any(|name| exe.ends_with(&format!("\\{name}")));
    SHELL_HOSTS.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() > 64 {
            s.clear();
        }
        s.insert(pid, host);
    });
    host
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Floating,
    Full,
}

/// Which bar a window is: the dock (it replaces Windows' taskbar), or the second bar of widgets
/// along the opposite screen edge (crate::dock::opposite).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Bar {
    #[default]
    Main,
    Second,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockWindowOptions {
    pub mode: Mode,
    /// Where along its edge a floating dock sits (Windows' own taskbar alignment, or the dock's).
    pub align: Align,
    /// Docks the window as an AppBar: it then spans the reserved strip.
    pub reserve_space: bool,
    pub bottom_margin: f32,
    /// Logical px the window reaches over the app above the strip, hiding its bottom frame line.
    pub strip_overlap: f32,
    /// Bar height in logical px (config.barHeight): the reserved strip follows it.
    pub bar_height: f32,
    /// Rows of widgets across the bar (two with "drugie piętro"): the strip is that many bars thick.
    pub rows: u32,
    /// The dock's edge.
    pub edge: Edge,
    /// The Windows taskbar's edge: where its hidden strip is, and whether Windows auto-hides it.
    pub windows_edge: Edge,
}

/// A popup's room: the work area of the dock's screen, physical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

struct Inner {
    window: Window,
    bar: Bar,
    options: DockWindowOptions,
    /// Content size in logical px (the dock view's onSize).
    size: (f32, f32),
    /// Logical thickness of the current AppBar, or -1 while not docked.
    reserved: f32,
    overlap: f32,
    reserved_edge: Edge,
    scale: f32,
    /// The window covers the hidden taskbar's own strip (off the bottom edge).
    covering: bool,
    taskbar: Option<(isize, u32)>,
    hidden_for_fullscreen: bool,
    /// Hidden by the "pokaż lub ukryj pasek" shortcut until it is pressed again.
    hidden_by_user: bool,
    /// Auto-hide slid the dock away: cloaked, so the apps beneath take the pointer.
    auto_cloaked: bool,
    shell_fullscreen: bool,
    lost_checks: u32,
    redock: Option<rt::TimerId>,
    watchdog: bool,
    disposed: bool,
    /// Explorer's taskbar, just shown again by restore_taskbar.
    restored: Option<isize>,
    off_shell: Option<Unsub>,
    /// The second bar's exit handler, dropped when it is switched off before the exit.
    off_exit: Option<Unsub>,
}

/// The dock window's native side; cheap to clone.
#[derive(Clone)]
pub struct DockWindow(Rc<RefCell<Inner>>);

thread_local! {
    static CURRENT: RefCell<Option<DockWindow>> = const { RefCell::new(None) };
    /// The second bar, while it is on.
    static SECOND: RefCell<Option<DockWindow>> = const { RefCell::new(None) };
    /// A layout is placing the window now; one asked meanwhile waits for the next loop turn.
    static IN_LAYOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LAYOUT_QUEUED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn to_appbar_edge(e: Edge) -> AppBarEdge {
    match e {
        Edge::Left => AppBarEdge::Left,
        Edge::Top => AppBarEdge::Top,
        Edge::Right => AppBarEdge::Right,
        Edge::Bottom => AppBarEdge::Bottom,
    }
}

fn vertical(e: Edge) -> bool {
    matches!(e, Edge::Left | Edge::Right)
}

impl Inner {
    /// The window spans a whole strip (its own AppBar, or the hidden taskbar's) rather than hugging the dock.
    fn spans_strip(&self) -> bool {
        self.reserved > 0.0 || self.covering
    }
}

fn snapshot_path() -> std::path::PathBuf {
    config_dir().join("taskbar-state.json")
}

/// The second bar's window handle while it runs, for the watchdog: a dock that dies leaves the
/// second bar's strip reserved too, and the watchdog gives it back.
fn second_hwnd_path() -> std::path::PathBuf {
    config_dir().join("second-bar.hwnd")
}

/// Whether the point (physical px) is in the rectangle.
fn rect_holds(r: super::win32::Rect, (x, y): (i32, i32)) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

impl DockWindow {
    /// The dock window, once attached.
    pub fn current() -> Option<DockWindow> {
        CURRENT.with(|c| c.borrow().clone())
    }

    pub fn handle() -> Option<HWND> {
        Self::current().map(|d| d.0.borrow().window.hwnd())
    }

    /// The second bar's window, while it is on.
    pub fn second() -> Option<DockWindow> {
        SECOND.with(|c| c.borrow().clone())
    }

    /// Every bar: the dock first, then the second bar.
    pub fn all() -> Vec<DockWindow> {
        Self::current().into_iter().chain(Self::second()).collect()
    }

    /// The bar whose window holds node `id` (widget ids are unique across the bars).
    pub fn bar_of_node(id: &str) -> Option<DockWindow> {
        Self::all()
            .into_iter()
            .find(|d| d.0.borrow().window.rect_of(id).is_some())
    }

    /// The bar whose window holds the screen point (physical px).
    pub fn bar_at(p: (i32, i32)) -> Option<DockWindow> {
        Self::all().into_iter().find(|d| rect_holds(window_rect(d.hwnd()), p))
    }

    /// The bar a popup belongs to: the one holding its anchor node, else the one under the
    /// pointer, else the dock.
    fn popup_bar(anchor: Option<&str>) -> Option<DockWindow> {
        anchor
            .and_then(Self::bar_of_node)
            .or_else(|| Self::bar_at(cursor_pos()))
            .or_else(Self::current)
    }

    /// Which bar this window is.
    pub fn bar(&self) -> Bar {
        self.0.borrow().bar
    }

    /// Takes over the dock's window.
    pub fn attach(window: Window, options: DockWindowOptions) -> DockWindow {
        let dock = Self::new(window, options, Bar::Main);
        // The dock replaces Windows' taskbar: it hides it for as long as it runs (the watchdog
        // brings it back however the dock ends). From the loop, once the dock is set up: hiding
        // it makes Explorer send its windows messages at once, and those must not land in the
        // middle of the setup.
        let d = dock.clone();
        crate::rt::set_timeout(0, move || {
            if !d.0.borrow().disposed {
                d.hide_taskbar();
                d.layout();
            }
        });
        let d = dock.clone();
        std::mem::forget(crate::services::exit::on_exit(move || {
            d.dispose();
            d.settle_taskbar_blocking(900);
        }));
        CURRENT.with(|c| *c.borrow_mut() = Some(dock.clone()));
        dock.layout();
        dock
    }

    /// Takes over the second bar's window; `dispose` (or the dock's exit) lets it go again.
    pub fn attach_second(window: Window, options: DockWindowOptions) -> DockWindow {
        let bar = Self::new(window, options, Bar::Second);
        let _ = std::fs::create_dir_all(config_dir());
        let _ = std::fs::write(second_hwnd_path(), key(bar.hwnd()).to_string());
        let d = bar.clone();
        let off_exit = crate::services::exit::on_exit(move || d.dispose());
        bar.0.borrow_mut().off_exit = Some(off_exit);
        SECOND.with(|c| *c.borrow_mut() = Some(bar.clone()));
        bar.layout();
        bar
    }

    fn new(window: Window, options: DockWindowOptions, bar: Bar) -> DockWindow {
        let hwnd = window.hwnd();
        exclude_from_peek(hwnd);
        let dock = DockWindow(Rc::new(RefCell::new(Inner {
            scale: window.scale(),
            window,
            bar,
            options,
            size: (0.0, 0.0),
            reserved: -1.0,
            overlap: 0.0,
            reserved_edge: Edge::Bottom,
            covering: false,
            taskbar: None,
            hidden_for_fullscreen: false,
            hidden_by_user: false,
            auto_cloaked: false,
            shell_fullscreen: false,
            lost_checks: 0,
            redock: None,
            watchdog: false,
            disposed: false,
            restored: None,
            off_shell: None,
            off_exit: None,
        })));
        let d = dock.clone();
        let off = on_shell_event(move |e| d.on_shell_event(e));
        dock.0.borrow_mut().off_shell = Some(off);
        dock
    }

    pub fn hwnd(&self) -> HWND {
        self.0.borrow().window.hwnd()
    }

    /// The dock's edge.
    pub fn edge(&self) -> Edge {
        self.0.borrow().options.edge
    }

    /// Its screen's scale (physical px per logical px).
    pub fn scale(&self) -> f32 {
        self.0.borrow().scale
    }

    /// Auto-hide: cloaks the dock once it has slid away, or shows it again.
    pub fn set_auto_cloak(&self, on: bool) {
        {
            let mut i = self.0.borrow_mut();
            if i.auto_cloaked == on || i.disposed {
                return;
            }
            i.auto_cloaked = on;
        }
        self.sync_cloak();
    }

    /// Cloaks the window while anything hides it (full screen, the shortcut, auto-hide), and
    /// stops its rendering meanwhile: hidden, the dock's animations (a CPU bar's glide each
    /// second) kept it drawing some 45 frames a second that nobody saw.
    fn sync_cloak(&self) {
        let (hwnd, hidden, window) = {
            let i = self.0.borrow();
            (
                i.window.hwnd(),
                i.hidden_for_fullscreen || i.hidden_by_user || i.auto_cloaked,
                i.window.clone(),
            )
        };
        // Back: render what changed before the cloak goes, so no stale frame shows.
        if !hidden {
            window.set_suspended(false);
        }
        cloak(hwnd, hidden);
        if hidden {
            window.set_suspended(true);
        }
    }

    /// A point's coordinate along the dock: x on a horizontal dock, y on a vertical one.
    pub fn along(p: Option<(i32, i32)>, area: Area) -> i32 {
        let vert = Self::current().is_some_and(|d| vertical(d.0.borrow().options.edge));
        match p {
            None if vert => area.y + area.height / 2,
            None => area.x + area.width / 2,
            Some((x, y)) => {
                if vert {
                    y
                } else {
                    x
                }
            }
        }
    }

    /// Centre of a dock node (by id) along its bar, in physical screen px.
    pub fn node_center(id: &str) -> Option<i32> {
        let d = Self::bar_of_node(id)?;
        let i = d.0.borrow();
        let b = i.window.rect_of(id)?;
        let r = window_rect(i.window.hwnd());
        let s = i.scale;
        Some(if vertical(i.options.edge) {
            r.top + ((b.y + b.h / 2.0) * s).round() as i32
        } else {
            r.left + ((b.x + b.w / 2.0) * s).round() as i32
        })
    }

    /// A dock node's border box on screen (physical px), on whichever bar holds it.
    pub fn node_screen_rect(id: &str) -> Option<Area> {
        let d = Self::bar_of_node(id)?;
        let i = d.0.borrow();
        let b = i.window.rect_of(id)?;
        let r = window_rect(i.window.hwnd());
        let s = i.scale;
        Some(Area {
            x: (r.left as f32 + b.x * s).round() as i32,
            y: (r.top as f32 + b.y * s).round() as i32,
            width: (b.w * s).round() as i32,
            height: (b.h * s).round() as i32,
        })
    }

    /// Where a popup of `width` × `height` physical px opens: beside the bar holding `anchor` (or
    /// the one under the pointer, else the dock) on its inner side, `gap` px away, centred on
    /// `center` (along the bar) or the pointer, kept inside `area`.
    pub fn place_popup(
        anchor: Option<&str>,
        width: i32,
        height: i32,
        gap: i32,
        area: Area,
        center: Option<i32>,
        fallback: f32,
    ) -> (i32, i32) {
        let dock = Self::popup_bar(anchor);
        let (edge, scale, inset, r) = match &dock {
            Some(d) => {
                let i = d.0.borrow();
                let inset = if i.spans_strip() && i.options.mode == Mode::Floating {
                    (i.options.bottom_margin * i.scale).round() as i32
                } else {
                    0
                };
                (i.options.edge, i.scale, inset, Some(window_rect(i.window.hwnd())))
            }
            None => (Edge::Bottom, 1.0, 0, None),
        };
        let at = center.unwrap_or_else(|| Self::along(Some(cursor_pos()), area));
        let clamp_x = |x: f32| {
            (x.round() as i32)
                .min(area.x + area.width - width - gap)
                .max(area.x + gap)
        };
        let clamp_y = |y: f32| {
            (y.round() as i32)
                .min(area.y + area.height - height - gap)
                .max(area.y + gap)
        };
        let thick = (fallback * scale).round() as i32;
        if vertical(edge) {
            let y = clamp_y(at as f32 - height as f32 / 2.0);
            if edge == Edge::Left {
                return (r.map_or(area.x + thick, |r| r.right - inset) + gap, y);
            }
            return (
                r.map_or(area.x + area.width - thick, |r| r.left + inset) - gap - width,
                y,
            );
        }
        let x = clamp_x(at as f32 - width as f32 / 2.0);
        if edge == Edge::Top {
            return (
                x,
                (r.map_or(area.y + thick, |r| r.bottom - inset) + gap).min(area.y + area.height - height - gap),
            );
        }
        (
            x,
            (r.map_or(area.y + area.height - thick, |r| r.top + inset) - gap - height).max(area.y + gap),
        )
    }

    /// Whether the pointer is on dock node `id` now, across the whole bar (across its row, when
    /// the dock has two).
    pub fn pointer_on(id: &str) -> bool {
        let Some(d) = Self::bar_of_node(id) else { return false };
        let i = d.0.borrow();
        let Some(b) = i.window.rect_of(id) else { return false };
        let r = window_rect(i.window.hwnd());
        let (px, py) = cursor_pos();
        let s = i.scale;
        let x0 = r.left as f32 + b.x * s;
        let y0 = r.top as f32 + b.y * s;
        let in_x = px as f32 >= x0 && px as f32 <= x0 + b.w * s;
        let in_y = py as f32 >= y0 && py as f32 <= y0 + b.h * s;
        let in_bar = px >= r.left && px <= r.right && py >= r.top && py <= r.bottom;
        let vert = vertical(i.options.edge);
        // Two rows: the pointer must be in the node's half of the bar.
        let same_row = i.options.rows < 2 || {
            let (mid, node, pointer) = if vert {
                ((r.left + r.right) as f32 / 2.0, x0 + b.w * s / 2.0, px as f32)
            } else {
                ((r.top + r.bottom) as f32 / 2.0, y0 + b.h * s / 2.0, py as f32)
            };
            (node < mid) == (pointer < mid)
        };
        in_bar && same_row && if vert { in_y } else { in_x }
    }

    /// Whether a press on node `target` landed on dock node `anchor` (itself or inside its span
    /// along the bar, and in its row when the dock has two).
    pub fn pressed_on(anchor: &str, target: Option<&str>) -> bool {
        let Some(target) = target else {
            return false;
        };
        if target == anchor {
            return true;
        }
        let Some(d) = Self::bar_of_node(anchor) else {
            return false;
        };
        let i = d.0.borrow();
        let (Some(a), Some(t)) = (i.window.rect_of(anchor), i.window.rect_of(target)) else {
            return false;
        };
        let vert = vertical(i.options.edge);
        let same_row = i.options.rows < 2 || {
            let r = window_rect(i.window.hwnd());
            let (mid, a, t) = if vert {
                (r.width() as f32 / i.scale / 2.0, a.x + a.w / 2.0, t.x + t.w / 2.0)
            } else {
                (r.height() as f32 / i.scale / 2.0, a.y + a.h / 2.0, t.y + t.h / 2.0)
            };
            (a < mid) == (t < mid)
        };
        same_row
            && if vert {
                t.y >= a.y - 0.5 && t.y + t.h <= a.y + a.h + 0.5
            } else {
                t.x >= a.x - 0.5 && t.x + t.w <= a.x + a.w + 0.5
            }
    }

    /// The first of `ids` whose node holds the point (window coordinates, logical px) in the bar
    /// under the pointer (a drag starts there), else in the dock.
    pub fn node_at(ids: &[&str], x: f32, y: f32) -> Option<String> {
        let d = Self::bar_at(cursor_pos()).or_else(Self::current)?;
        let i = d.0.borrow();
        ids.iter()
            .find(|id| i.window.rect_of(id).is_some_and(|b| b.contains(x, y)))
            .map(|s| s.to_string())
    }

    /// The first of `ids` whose node holds the screen point (physical px), on any bar.
    pub fn node_at_screen(ids: &[String], p: (i32, i32)) -> Option<String> {
        ids.iter()
            .find(|id| {
                Self::node_screen_rect(id)
                    .is_some_and(|a| p.0 >= a.x && p.0 < a.x + a.width && p.1 >= a.y && p.1 < a.y + a.height)
            })
            .cloned()
    }

    pub fn update(&self, options: DockWindowOptions) {
        let before = std::mem::replace(&mut self.0.borrow_mut().options, options);
        if before.windows_edge != options.windows_edge {
            // Moved to another edge: auto-hide at the bottom, the normal state elsewhere.
            self.rehide_taskbar(true);
        }
        self.layout();
    }

    /// Border-box size in logical px, as reported by the dock view's onSize.
    pub fn set_content_size(&self, width: f32, height: f32) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        {
            let mut i = self.0.borrow_mut();
            if i.size == (width, height) {
                return;
            }
            i.size = (width, height);
        }
        self.layout();
    }

    /// Places the window for the current options: over its AppBar strip, over the hidden
    /// taskbar's strip off the bottom edge, or sized to the dock at the edge of its screen.
    pub fn layout(&self) {
        // Moving the window renders it at once, and its new size comes straight back here: that
        // one waits for the next loop turn instead of nesting a layout inside this one.
        if IN_LAYOUT.with(|l| l.get()) {
            if !LAYOUT_QUEUED.with(|q| q.replace(true)) {
                let d = self.clone();
                rt::set_timeout(0, move || {
                    LAYOUT_QUEUED.with(|q| q.set(false));
                    d.layout();
                });
            }
            return;
        }
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                IN_LAYOUT.with(|l| l.set(false));
            }
        }
        IN_LAYOUT.with(|l| l.set(true));
        let _done = Done;
        self.layout_now();
    }

    fn layout_now(&self) {
        if self.0.borrow().disposed {
            return;
        }
        let screen = self.0.borrow().window.screen();
        self.0.borrow_mut().scale = screen.scale;
        let (o, size, taskbar) = {
            let i = self.0.borrow();
            (i.options, i.size, i.taskbar)
        };
        // The second bar stands where the dock left Windows' taskbar hidden, as the dock does.
        let taskbar = match self.bar() {
            Bar::Main => taskbar,
            Bar::Second => Self::current().and_then(|d| d.0.borrow().taskbar),
        };
        let full = o.mode == Mode::Full;
        let edge = o.edge;
        // Off the bottom edge Windows does not auto-hide its taskbar: it stays hidden in the
        // normal state and keeps its strip reserved. A dock on that edge covers the strip.
        if edge != Edge::Bottom
            && edge == o.windows_edge
            && let Some((tray, _)) = taskbar
            && (o.reserve_space || full)
        {
            self.unreserve();
            if size.0 == 0.0 {
                return;
            }
            let r = window_rect(super::win32::from_key(tray));
            if r.width() <= 0 || r.height() <= 0 {
                return;
            }
            self.0.borrow_mut().covering = true;
            // Not under a borrow: moving the window renders it at once, and its size report
            // comes back here (set_content_size).
            let window = self.0.borrow().window.clone();
            window.set_bounds(r.left, r.top, r.width(), r.height());
            return;
        }
        self.0.borrow_mut().covering = false;
        if o.reserve_space {
            // Not before the first render: the strip's thickness depends on the dock's size.
            if size.0 == 0.0 {
                return;
            }
            let thickness = o.bar_height * o.rows.max(1) as f32 + if full { 0.0 } else { o.bottom_margin * 2.0 };
            self.dock(
                edge,
                thickness,
                if edge == Edge::Bottom { o.strip_overlap } else { 0.0 },
            );
            return;
        }
        self.unreserve();
        if size.0 == 0.0 {
            return;
        }
        let scale = screen.scale;
        let vert = vertical(edge);
        let width = if full && !vert {
            screen.width
        } else {
            (size.0 * scale).ceil() as i32
        };
        let height = if full && vert {
            screen.height
        } else {
            (size.1 * scale).ceil() as i32
        };
        let margin = if full {
            0
        } else {
            (o.bottom_margin * scale).round() as i32
        };
        // With the taskbar hidden the dock takes its place; otherwise it stays beside what it reserves.
        let (ox, oy, ow, oh) = if taskbar.is_some() {
            (screen.x, screen.y, screen.width, screen.height)
        } else {
            (
                screen.work.left,
                screen.work.top,
                screen.work.width(),
                screen.work.height(),
            )
        };
        let start = o.align == Align::Left;
        let end = o.align == Align::Right;
        let x = if vert {
            if edge == Edge::Left {
                ox + margin
            } else {
                ox + ow - margin - width
            }
        } else if full {
            screen.x
        } else if start {
            screen.x + margin
        } else if end {
            screen.x + screen.width - margin - width
        } else {
            screen.x + ((screen.width - width) as f32 / 2.0).round() as i32
        };
        let y = if vert {
            if full {
                screen.y
            } else if start {
                screen.y + margin
            } else if end {
                screen.y + screen.height - margin - height
            } else {
                screen.y + ((screen.height - height) as f32 / 2.0).round() as i32
            }
        } else if edge == Edge::Top {
            oy + margin
        } else {
            oy + oh - margin - height
        };
        let window = self.0.borrow().window.clone();
        window.set_bounds(x, y, width, height);
    }

    /// Docks the window as an AppBar, `thickness` logical px reserved, the window `overlap` px over
    /// the app beside it. Only a new thickness, overlap or edge docks again.
    fn dock(&self, edge: Edge, thickness: f32, overlap: f32) {
        {
            let mut i = self.0.borrow_mut();
            if thickness == i.reserved && overlap == i.overlap && edge == i.reserved_edge {
                return;
            }
            i.reserved = thickness;
            i.overlap = overlap;
            i.reserved_edge = edge;
        }
        let window = self.0.borrow().window.clone();
        window.app_bar(Some((to_appbar_edge(edge), thickness, overlap)));
    }

    fn unreserve(&self) {
        let window = {
            let mut i = self.0.borrow_mut();
            if i.reserved <= 0.0 {
                return;
            }
            i.reserved = -1.0;
            i.lost_checks = 0;
            if let Some(t) = i.redock.take() {
                rt::clear(t);
            }
            i.window.clone()
        };
        window.app_bar(None);
    }

    fn hide_taskbar(&self) {
        if self.0.borrow().taskbar.is_some() {
            return;
        }
        let Some(tray) = explorer_tray() else { return };
        let snapshot = snapshot_path();
        // Exclusive creation keeps the first clean snapshot across crashes and restarts.
        let _ = std::fs::create_dir_all(config_dir());
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&snapshot) {
            use std::io::Write;
            let _ = write!(f, "{}", taskbar_state());
        }
        let state = match std::fs::read_to_string(&snapshot)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            Some(s) if s <= 3 => s,
            _ => {
                elog!("[dock] invalid taskbar state snapshot");
                return;
            }
        };
        self.0.borrow_mut().taskbar = Some((key(tray), state));
        self.start_watchdog(state);
        let want = self.hidden_state();
        if taskbar_state() != want {
            set_taskbar_state(want);
        }
        show_window(tray, SW_HIDE);
    }

    /// A process outside this one that brings the taskbar back when the dock dies, even killed:
    /// this exe again, `--restore-taskbar <pid> <state> <dock hwnd> <snapshot>`.
    fn start_watchdog(&self, state: u32) {
        if std::mem::replace(&mut self.0.borrow_mut().watchdog, true) {
            return;
        }
        let exe = std::env::current_exe()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let pid = std::process::id().to_string();
        let state = state.to_string();
        let hwnd = key(self.hwnd()).to_string();
        let snapshot = snapshot_path().to_string_lossy().into_owned();
        crate::runtime::proc::run(&[&exe, "--restore-taskbar", &pid, &state, &hwnd, &snapshot]);
    }

    fn restore_taskbar(&self) {
        let Some((tray, state)) = self.0.borrow_mut().taskbar.take() else {
            return;
        };
        set_taskbar_state(state);
        show_window(super::win32::from_key(tray), SW_SHOWNA);
        self.0.borrow_mut().restored = Some(tray);
        let _ = std::fs::remove_file(snapshot_path());
    }

    /// After quitting: Explorer hides its taskbar once more a moment after ABM_SETSTATE turns
    /// auto-hide off, so the restore is repeated until it holds (blocking: the process is ending).
    fn settle_taskbar_blocking(&self, ms: u64) {
        let Some(tray) = self.0.borrow().restored else { return };
        let tray = super::win32::from_key(tray);
        let mut waited = 0;
        while waited < ms {
            std::thread::sleep(std::time::Duration::from_millis(50));
            waited += 50;
            if !is_window_visible(tray) {
                show_window(tray, SW_SHOWNA);
            }
        }
    }

    /// Explorer's ABN_FULLSCREENAPP for this screen.
    pub fn set_shell_fullscreen(&self, on: bool) {
        self.0.borrow_mut().shell_fullscreen = on;
        self.check_fullscreen();
    }

    /// Gets out of the way of a full-screen window as soon as one takes the screen, and comes back
    /// over it while Start, Search, a flyout or Task View is in front, as Explorer's taskbar does,
    /// and while the dock is in use: its Start menu (the Win key) or another of its popups open,
    /// or one of its windows in front. The dock stays on top and is cloaked (not drawn, no input,
    /// AppBar kept).
    pub fn check_fullscreen(&self) -> bool {
        if self.0.borrow().disposed {
            return false;
        }
        let hwnd = self.hwnd();
        give_back_foreground(hwnd);
        let shell_fs = self.0.borrow().shell_fullscreen;
        let in_use =
            crate::menu::popup_open() || foreground_window().is_some_and(|w| window_pid(w) == std::process::id());
        // Judged even while in use, so the app behind the dock's popups stays noted.
        let app = fullscreen_in_front(hwnd, shell_fs);
        let fullscreen = !in_use && app;
        if fullscreen != self.0.borrow().hidden_for_fullscreen {
            self.0.borrow_mut().hidden_for_fullscreen = fullscreen;
            // Back over the app: above it too, when the app is always on top (many games are).
            if !fullscreen {
                raise_topmost(hwnd);
            }
            // Nothing the dock draws can be seen now: pollers and timers rest until it returns.
            let hidden = fullscreen || self.0.borrow().hidden_by_user;
            if self.bar() == Bar::Main {
                set_dock_covered(hidden);
            }
            self.sync_cloak();
            // With the dock still on top, Explorer shows its own taskbar over the app: keep it hidden.
            self.rehide_taskbar(false);
        }
        fullscreen
    }

    /// Hidden by the shortcut now.
    pub fn hidden_by_user(&self) -> bool {
        self.0.borrow().hidden_by_user
    }

    /// The shortcut's "pokaż lub ukryj pasek": cloaked as for a full-screen app (its strip stays
    /// reserved) until the shortcut comes again.
    pub fn toggle_hidden_by_user(&self) {
        let hidden = !self.0.borrow().hidden_by_user;
        self.0.borrow_mut().hidden_by_user = hidden;
        let covered = hidden || self.0.borrow().hidden_for_fullscreen;
        if self.bar() == Bar::Main {
            set_dock_covered(covered);
        }
        // Shown again, an auto-hidden dock stays slid away until the pointer calls it.
        self.sync_cloak();
    }

    fn on_shell_event(&self, e: &ShellEvent) {
        if self.0.borrow().disposed {
            return;
        }
        match e {
            ShellEvent::TrayShown | ShellEvent::ExplorerRestarted => self.rehide_taskbar(false),
            // Restart, shut down or log off: Windows kills the dock and its watchdog without an
            // exit, and Explorer keeps the auto-hide state across the restart: put it back now.
            ShellEvent::SessionEnd => self.restore_taskbar(),
            ShellEvent::Display => {
                self.layout();
                self.verify_reservation();
            }
            ShellEvent::Setting { action, .. } if *action == super::shell_events::SPI_SETWORKAREA => {
                self.layout();
                self.verify_reservation();
            }
            _ => {}
        }
    }

    /// Releases the AppBar and docks it anew after a short pause, so Explorer is ready for AppBars.
    fn reregister(&self) {
        self.unreserve();
        let d = self.clone();
        let t = rt::set_timeout(1500, move || d.layout());
        self.0.borrow_mut().redock = Some(t);
    }

    /// The state the hidden taskbar is kept in: auto-hide at the bottom (the dock's AppBar takes
    /// the strip); elsewhere Windows ignores auto-hide, so the user's state without it.
    fn hidden_state(&self) -> u32 {
        let i = self.0.borrow();
        let state = i.taskbar.map_or(0, |(_, s)| s);
        if i.options.windows_edge == Edge::Bottom {
            ABS_AUTOHIDE
        } else {
            state & !ABS_AUTOHIDE
        }
    }

    /// Explorer shows the taskbar again on its own (Start menu, notifications, Explorer restart).
    fn rehide_taskbar(&self, force: bool) {
        if self.0.borrow().taskbar.is_none() {
            return;
        }
        let tray = explorer_tray();
        if let Some(t) = tray
            && let Some((h, _)) = self.0.borrow_mut().taskbar.as_mut()
            && *h != key(t)
        {
            *h = key(t);
        }
        if let Some(tray) = tray
            && (force || is_window_visible(tray))
        {
            // ABM_SETSTATE is synchronous and makes Explorer show its taskbar again: set it only
            // when the auto-hide bit differs, or the two keep answering each other.
            let want = self.hidden_state();
            if taskbar_state() & ABS_AUTOHIDE != want & ABS_AUTOHIDE {
                set_taskbar_state(want);
            }
            // Async: a plain ShowWindow on Explorer's window waits for its busy thread.
            show_window_async(tray, SW_HIDE);
        }
    }

    /// Checks that the strip is really reserved (the work area ends where the strip starts); one
    /// that went missing is registered anew, twice at most until it holds.
    fn verify_reservation(&self) {
        let (reserved, disposed, hidden, overlap, edge) = {
            let i = self.0.borrow();
            (
                i.reserved,
                i.disposed,
                i.hidden_for_fullscreen,
                i.overlap,
                i.reserved_edge,
            )
        };
        if reserved <= 0.0 || disposed || hidden {
            return;
        }
        let screen = self.0.borrow().window.screen();
        let r = window_rect(self.hwnd());
        let over = (overlap * screen.scale).round() as i32;
        let w = screen.work;
        let ok = match edge {
            Edge::Bottom => (w.bottom - (r.top + over)).abs() <= 1,
            Edge::Top => (w.top - r.bottom).abs() <= 1,
            Edge::Left => (w.left - r.right).abs() <= 1,
            Edge::Right => (w.right - r.left).abs() <= 1,
        };
        let checks = {
            let mut i = self.0.borrow_mut();
            i.lost_checks = if ok { 0 } else { i.lost_checks + 1 };
            i.lost_checks
        };
        if !ok && checks <= 2 {
            self.reregister();
        }
    }

    pub fn dispose(&self) {
        let (off, off_exit) = {
            let mut i = self.0.borrow_mut();
            if i.disposed {
                return;
            }
            i.disposed = true;
            (i.off_shell.take(), i.off_exit.take())
        };
        if let Some(off) = off {
            off();
        }
        BEHIND.with(|b| b.borrow_mut().remove(&key(self.hwnd())));
        self.unreserve();
        self.restore_taskbar();
        if self.bar() == Bar::Second {
            let _ = std::fs::remove_file(second_hwnd_path());
            SECOND.with(|c| {
                let mut c = c.borrow_mut();
                if c.as_ref().is_some_and(|d| Rc::ptr_eq(&d.0, &self.0)) {
                    *c = None;
                }
            });
            // Unregistering last: the handler holds this bar, and dropping it may drop the bar.
            if let Some(off) = off_exit {
                off();
            }
        }
    }
}

/// `--restore-taskbar <dock pid> <state> <dock hwnd> <snapshot>`: waits outside the dock for it to
/// end, removes its AppBar and restores the first taskbar snapshot (the original's
/// restore-taskbar.ps1). A normal exit deletes the snapshot first, so an old watchdog never undoes
/// a later session; after a crash the snapshot stays, so the next dock never captures dirty state.
pub fn watchdog_main(args: &[String]) -> i32 {
    let num = |i: usize| args.get(i).and_then(|s| s.parse::<i64>().ok());
    let (Some(pid), Some(mut state), Some(dock)) = (num(0), num(1), num(2)) else {
        return 2;
    };
    super::process_wait::wait_for_process_exit(pid as u32, u32::MAX);
    // The second bar's strip, when the dock died with it on.
    if let Some(second) = std::fs::read_to_string(second_hwnd_path())
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
    {
        remove_app_bar(second);
        let _ = std::fs::remove_file(second_hwnd_path());
    }
    if let Some(snapshot) = args.get(3) {
        let Ok(text) = std::fs::read_to_string(snapshot) else {
            return 0;
        };
        match parse_snapshot(&text) {
            Some(s) => state = s,
            None => return 3,
        }
    }
    restore_native_taskbar(dock, Some(state));
    0
}

/// A taskbar state snapshot's text: ABS_* bits, 0–3.
fn parse_snapshot(text: &str) -> Option<i64> {
    text.trim().parse::<i64>().ok().filter(|s| (0..=3).contains(s))
}

/// `--restore`: brings Windows' taskbar back whether or not a dock runs (main.rs closes a running
/// one first). The state the first dock found, when a snapshot of it is left (a dock that crashed
/// or was killed keeps it), else the state as it is; then Explorer's taskbar shows, again for a
/// moment in case Explorer hides it once more after the state change.
pub fn restore_main() -> i32 {
    let snapshot = snapshot_path();
    let state = std::fs::read_to_string(&snapshot).ok().and_then(|t| parse_snapshot(&t));
    restore_native_taskbar(0, state);
    if state.is_some() {
        let _ = std::fs::remove_file(&snapshot);
    }
    for _ in 0..18 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if let Some(tray) = explorer_tray()
            && !is_window_visible(tray)
        {
            show_window(tray, SW_SHOWNA);
        }
    }
    let shown = explorer_tray().is_some_and(is_window_visible);
    println!(
        "{}",
        if shown {
            "Pasek zadań Windows jest widoczny."
        } else {
            "Nie znaleziono paska zadań Eksploratora."
        }
    );
    if shown { 0 } else { 1 }
}

/// Releases the AppBar of `dock` (a dock window's key, 0 for none), sets the taskbar's `state`
/// (ABM_SETSTATE, when given) and shows each of Explorer's taskbar windows.
/// ABM_REMOVE for a window that is gone: its strip goes back to the apps.
fn remove_app_bar(hwnd: i64) {
    use windows::Win32::UI::Shell::{ABM_REMOVE, APPBARDATA, SHAppBarMessage};
    unsafe {
        let mut d = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: super::win32::from_key(hwnd as isize),
            ..Default::default()
        };
        SHAppBarMessage(ABM_REMOVE, &mut d);
    }
}

fn restore_native_taskbar(dock: i64, state: Option<i64>) {
    use windows::Win32::UI::Shell::{ABM_REMOVE, ABM_SETSTATE, APPBARDATA, SHAppBarMessage};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, SHOW_WINDOW_CMD, ShowWindow};
    use windows::core::{PCWSTR, w};
    unsafe {
        let mut d = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        if dock != 0 {
            // ABM_REMOVE: release the dead dock's reservation first.
            d.hWnd = super::win32::from_key(dock as isize);
            SHAppBarMessage(ABM_REMOVE, &mut d);
            d.hWnd = HWND::default();
        }
        if let Some(state) = state {
            d.lParam = windows::Win32::Foundation::LPARAM(state as isize);
            SHAppBarMessage(ABM_SETSTATE, &mut d);
        }
        let mut after = HWND::default();
        while let Ok(tray) = FindWindowExW(HWND::default(), after, w!("Shell_TrayWnd"), PCWSTR::null()) {
            if tray.is_invalid() {
                break;
            }
            if exe_path_of(window_pid(tray))
                .to_ascii_lowercase()
                .ends_with("\\explorer.exe")
            {
                let _ = ShowWindow(tray, SHOW_WINDOW_CMD(SW_SHOWNA));
            }
            after = tray;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_hold_a_taskbar_state() {
        assert_eq!(parse_snapshot("0"), Some(0));
        assert_eq!(parse_snapshot(" 3\r\n"), Some(3));
        assert_eq!(parse_snapshot("4"), None);
        assert_eq!(parse_snapshot("-1"), None);
        assert_eq!(parse_snapshot(""), None);
    }
}
