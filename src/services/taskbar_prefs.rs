//! Port of `src/services/taskbar-prefs.ts`: Windows taskbar settings the dock mirrors
//! (Settings > Personalization > Taskbar).

use std::cell::{Cell, RefCell};

use crate::config::{self, DockAlign, DockEdgeChoice, DockSize};
use crate::native::registry::{read_user_binary, read_user_dword};
use crate::native::shell_events::{SPI_SETWORKAREA, ShellEvent, WatchId, on_shell_event, on_watch_change};
use crate::native::shell_icon::system_scale;
use crate::native::win32::{ABS_AUTOHIDE, explorer_tray, taskbar_state, window_rect};
use crate::rt;
use crate::util::{Listeners, Unsub, js_round, subscribe};

const ADVANCED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";

/// Left or centre: Taskbar behaviors > Taskbar alignment. The dock can also sit at the end of its
/// edge (`Right`: the right of a bottom dock, the bottom of a side one); Windows cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Center,
    Left,
    Right,
}

/// The screen edge the bar sits on (ABE_* order: 0 left, 1 top, 2 right, 3 bottom).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

impl Edge {
    fn from_abe(v: u32) -> Option<Edge> {
        [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom]
            .get(v as usize)
            .copied()
    }
}

/// How the taskbar combines buttons: 0 always, 1 when the taskbar is full, 2 never.
pub type GlomLevel = u8;

#[derive(Clone, Debug, PartialEq)]
pub struct TaskbarPrefs {
    /// Taskbar behaviors > Taskbar alignment.
    pub align: Align,
    /// Windows accent colour (Personalization > Colors), for the active-app indicator.
    pub accent: String,
    /// Height of Explorer's taskbar in logical px (48 on Windows 11), which the dock takes by default.
    pub height: f64,
    /// Taskbar items > Search: 0 hidden, 1 icon, 2 box, 3 icon and label (SearchboxTaskbarMode).
    pub search: u8,
    /// System > For developers > End task in the taskbar's right-click menu.
    pub end_task: bool,
    /// Taskbar behaviors > Taskbar location.
    pub edge: Edge,
    /// "Show my taskbar apps on": all desktops (VirtualDesktopTaskbarFilter 0) or only the one in use.
    pub all_desktops: bool,
    /// Multiple displays > Show my taskbar on all displays (MMTaskbarEnabled).
    pub mm_enabled: bool,
    /// MMTaskbarMode: 0 all taskbars, 1 main + where the window is, 2 only where the window is.
    pub mm_mode: u8,
    /// Combine taskbar buttons and hide labels (TaskbarGlomLevel).
    pub glom: GlomLevel,
    /// The same, for the taskbars on the other displays (MMTaskbarGlomLevel).
    pub mm_glom: GlomLevel,
}

impl Default for TaskbarPrefs {
    fn default() -> Self {
        Self {
            align: Align::Center,
            accent: "#0a84ff".into(),
            height: 48.0,
            search: 1,
            end_task: false,
            edge: Edge::Bottom,
            all_desktops: false,
            mm_enabled: false,
            mm_mode: 0,
            glom: 0,
            mm_glom: 0,
        }
    }
}

thread_local! {
    static PREFS: RefCell<TaskbarPrefs> = RefCell::new(TaskbarPrefs::default());
    static LISTENERS: Listeners<()> = Listeners::default();
    static WATCHING: Cell<bool> = const { Cell::new(false) };
    static SETTLE: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
}

/// The current settings.
pub fn get() -> TaskbarPrefs {
    PREFS.with(|p| p.borrow().clone())
}

/// Reads one setting without cloning the rest.
pub fn with<R>(f: impl FnOnce(&TaskbarPrefs) -> R) -> R {
    PREFS.with(|p| f(&p.borrow()))
}

/// TaskbarGlomLevel / MMTaskbarGlomLevel in Explorer\Advanced; missing means 0 (always combine).
fn read_glom(name: &str) -> GlomLevel {
    match read_user_dword(ADVANCED, name) {
        Some(v @ (1 | 2)) => v as u8,
        _ => 0,
    }
}

/// Explorer\Advanced\TaskbarLocation (the ABE_* numbers), else byte 12 of StuckRects3\Settings,
/// where older builds keep it.
fn read_edge() -> Edge {
    if let Some(edge) = read_user_dword(ADVANCED, "TaskbarLocation").and_then(Edge::from_abe) {
        return edge;
    }
    let stuck = read_user_binary(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StuckRects3",
        "Settings",
    );
    if let Some(edge) = stuck
        .filter(|s| s.len() > 12)
        .and_then(|s| Edge::from_abe(s[12] as u32))
    {
        return edge;
    }
    Edge::Bottom
}

/// The edge the dock sits on: the one Windows' taskbar is set to, or the dock's own choice.
pub fn dock_edge() -> Edge {
    match config::get(|c| c.dock_edge) {
        DockEdgeChoice::System => with(|p| p.edge),
        DockEdgeChoice::Bottom => Edge::Bottom,
        DockEdgeChoice::Left => Edge::Left,
        DockEdgeChoice::Right => Edge::Right,
    }
}

/// Off the bottom edge Windows does not auto-hide its taskbar: hidden, it keeps its strip reserved,
/// and a dock on that same edge covers the strip (its thickness is Windows'). False when the dock
/// sits on another edge than the taskbar, or at the bottom.
pub fn dock_covers_taskbar_strip() -> bool {
    let windows = with(|p| p.edge);
    windows != Edge::Bottom && dock_edge() == windows
}

/// The bar's height in logical px: the size preset (or Windows' taskbar height `taskbar`, or the
/// user's own `barHeight`), times the scale, on even px.
pub fn dock_bar_height(taskbar: f64) -> f64 {
    let (size, configured, scale) = config::get(|c| (c.dock_size, c.bar_height, c.dock_scale));
    bar_height_for(size, configured, scale, taskbar)
}

fn bar_height_for(size: DockSize, configured: f64, scale: f64, taskbar: f64) -> f64 {
    use crate::theme::{BAR_HEIGHT_MAX, BAR_HEIGHT_MIN};
    let base = size
        .preset_height()
        .unwrap_or(if configured != 0.0 { configured } else { taskbar });
    let base = BAR_HEIGHT_MIN.max(BAR_HEIGHT_MAX.min(base));
    let scale = if scale.is_finite() {
        scale.clamp(75.0, 150.0)
    } else {
        100.0
    } / 100.0;
    (js_round(base * scale / 2.0) * 2.0).clamp(30.0, 120.0)
}

/// A dock on the left or right edge: a column instead of a row.
pub fn dock_vertical() -> bool {
    matches!(dock_edge(), Edge::Left | Edge::Right)
}

fn read_end_task() -> bool {
    read_user_dword(&format!("{ADVANCED}\\TaskbarDeveloperSettings"), "TaskbarEndTask") == Some(1)
}

fn read_search_mode() -> u8 {
    match read_user_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Search",
        "SearchboxTaskbarMode",
    ) {
        Some(v @ 0..=3) => v as u8,
        _ => 1,
    }
}

/// The thickness Windows gives its taskbar (height, or width on a side edge), measured on
/// Explorer's own taskbar window (it keeps its size while the dock hides it). An auto-hidden
/// taskbar is a sliver: then the last thickness stands.
fn read_taskbar_height(edge: Edge) -> Option<f64> {
    let tray = explorer_tray()?;
    if taskbar_state() & ABS_AUTOHIDE != 0 {
        return None;
    }
    let rect = window_rect(tray);
    let side = matches!(edge, Edge::Left | Edge::Right);
    let px = if side {
        rect.right - rect.left
    } else {
        rect.bottom - rect.top
    };
    let height = js_round(px as f64 / system_scale());
    (32.0..=120.0).contains(&height).then_some(height)
}

/// Stored as 0xAABBGGRR.
fn read_accent() -> Option<String> {
    let v = read_user_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")?;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        v & 0xff,
        (v >> 8) & 0xff,
        (v >> 16) & 0xff
    ))
}

/// TaskbarAl: 0 = left, 1 or missing = centre (the Windows 11 default).
fn read_alignment() -> Align {
    if read_user_dword(ADVANCED, "TaskbarAl") == Some(0) {
        Align::Left
    } else {
        Align::Center
    }
}

/// MMTaskbarEnabled: 1 shows Explorer's taskbar on every display (Windows 11 default on).
fn read_multi_mon_enabled() -> bool {
    read_user_dword(ADVANCED, "MMTaskbarEnabled") == Some(1)
}

/// MMTaskbarMode (0 or missing = all taskbars).
fn read_multi_mon_mode() -> u8 {
    match read_user_dword(ADVANCED, "MMTaskbarMode") {
        Some(v @ (1 | 2)) => v as u8,
        _ => 0,
    }
}

/// Runs `f` after a taskbar setting the dock mirrors changed; returns the unsubscribe function.
pub fn on_taskbar_prefs_change(f: impl Fn() + 'static) -> Unsub {
    subscribe(&LISTENERS, move |_| f())
}

/// Reads every setting; tells the listeners when one changed.
fn tick() {
    let edge = read_edge();
    let next = PREFS.with(|p| {
        let p = p.borrow();
        TaskbarPrefs {
            align: read_alignment(),
            edge,
            height: read_taskbar_height(edge).unwrap_or(p.height),
            accent: read_accent().unwrap_or_else(|| p.accent.clone()),
            search: read_search_mode(),
            end_task: read_end_task(),
            all_desktops: read_user_dword(ADVANCED, "VirtualDesktopTaskbarFilter") == Some(0),
            mm_enabled: read_multi_mon_enabled(),
            mm_mode: read_multi_mon_mode(),
            glom: read_glom("TaskbarGlomLevel"),
            mm_glom: read_glom("MMTaskbarGlomLevel"),
        }
    });
    let changed = PREFS.with(|p| {
        let mut p = p.borrow_mut();
        if *p == next {
            return false;
        }
        *p = next;
        true
    });
    if changed {
        LISTENERS.with(|l| l.emit(&()));
    }
}

/// Reads the settings now. Shell-events calls `settings_changed` when Windows says they changed
/// (registry keys Explorer\Advanced, Search and DWM; WM_SETTINGCHANGE "TraySettings",
/// "ImmersiveColorSet"; display/DPI changes). Nothing is polled.
pub fn watch_taskbar_prefs() {
    if WATCHING.with(|w| w.replace(true)) {
        return;
    }
    rt::guard("taskbar-prefs", tick);
    std::mem::forget(on_watch_change(
        &[WatchId::Advanced, WatchId::Search, WatchId::Dwm],
        registry_changed,
        150,
    ));
    std::mem::forget(on_shell_event(|e| {
        let relevant = match e {
            ShellEvent::Display | ShellEvent::ExplorerRestarted => true,
            ShellEvent::Setting { action, area } => {
                area == "TraySettings" || area == "ImmersiveColorSet" || *action == SPI_SETWORKAREA
            }
            _ => false,
        };
        if relevant {
            settings_changed();
        }
    }));
}

/// A watched registry key changed: read again now.
pub fn registry_changed() {
    if WATCHING.with(|w| w.get()) {
        rt::guard("taskbar-prefs", tick);
    }
}

/// A display, Explorer restart or relevant WM_SETTINGCHANGE: Explorer resizes its taskbar a
/// moment after announcing the change, so read again 300 ms later.
pub fn settings_changed() {
    if !WATCHING.with(|w| w.get()) {
        return;
    }
    SETTLE.with(rt::clear_slot);
    let id = rt::set_timeout(300, || {
        SETTLE.with(|s| s.set(None));
        rt::guard("taskbar-prefs", tick);
    });
    SETTLE.with(|s| s.set(Some(id)));
}

/// The dock's alignment: the user's choice, or Windows' own when set to follow it.
pub fn dock_align() -> Align {
    match config::get(|c| c.align) {
        DockAlign::Center => Align::Center,
        DockAlign::Left => Align::Left,
        DockAlign::Right => Align::Right,
        DockAlign::System => with(|p| p.align),
    }
}

/// The dock stands in for the main taskbar, which Explorer keeps on the primary display. With
/// "only the taskbar where the window is open" (MMTaskbarEnabled=1, MMTaskbarMode=2) the main
/// taskbar lists only the windows on its display, so the dock does the same.
pub fn buttons_on_own_display_only() -> bool {
    with(|p| p.mm_enabled && p.mm_mode == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_height_follows_the_preset_and_the_scale() {
        // Windows' 48 px taskbar, nothing set.
        assert_eq!(bar_height_for(DockSize::System, 0.0, 100.0, 48.0), 48.0);
        // An older config's own height still counts under "as in Windows".
        assert_eq!(bar_height_for(DockSize::System, 64.0, 100.0, 48.0), 64.0);
        assert_eq!(bar_height_for(DockSize::Custom, 52.0, 100.0, 48.0), 52.0);
        assert_eq!(bar_height_for(DockSize::Small, 64.0, 100.0, 48.0), 40.0);
        assert_eq!(bar_height_for(DockSize::Large, 0.0, 150.0, 48.0), 96.0);
        assert_eq!(bar_height_for(DockSize::Medium, 0.0, 75.0, 48.0), 42.0);
        // Out of range: clamped to 75–150 % and to even px.
        assert_eq!(bar_height_for(DockSize::System, 0.0, 300.0, 48.0), 72.0);
        assert_eq!(bar_height_for(DockSize::System, 0.0, 10.0, 49.0), 36.0);
        assert_eq!(bar_height_for(DockSize::System, 0.0, f64::NAN, 48.0), 48.0);
    }
}
