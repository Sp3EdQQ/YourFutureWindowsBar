//! Docks on the other displays (optional), after opentaskbar's SecondaryDockWindow: on each display
//! but the main dock's, a small dock at the bottom of its work area lists the apps whose windows
//! are on that display. A click brings the app's latest window there forward, or minimizes its
//! windows there when one is in front; a middle click starts another window; right-click lists its
//! windows there. These docks float above Explorer's own taskbar on that display (when it shows
//! one) and reserve no space; behind a full-screen app on their display they step aside.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::config;
use crate::native::dock_window::DockWindow;
use crate::native::monitors::{Monitor, PopupItem, monitors, popup_menu};
use crate::native::shell_events::{SPI_SETWORKAREA, ShellEvent, on_shell_event};
use crate::native::win32::{Rect, fullscreen_app_active, minimize_window, monitor_of};
use crate::rt;
use crate::services::icons::icon_for;
use crate::services::taskbar_prefs::{Align as TAlign, dock_align};
use crate::services::windows::{
    Desktop, RunningApp, apps_everywhere, close_app, desktop, focus_window, launch, windows_poller,
};
use crate::theme::{device_px, dock_background, ui};
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{Align, El, Fit, Justify, label, pressable, row, view};
use crate::util::Unsub;
use crate::widgets::ui::icon_hover;

pub const SECONDARY_TITLE: &str = "WindowsBar Dock 2";

/// One app on a display's dock: its windows there, most recently used first.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub exe: String,
    pub name: String,
    /// (window, title, minimized)
    pub windows: Vec<(isize, String, bool)>,
    /// One of them is the window in front.
    pub active: bool,
    pub attention: bool,
}

/// The apps with windows on a display (`on` tells which windows are), in the dock's order.
pub fn entries_on(apps: &[RunningApp], active: isize, flashing: &[isize], on: impl Fn(isize) -> bool) -> Vec<Entry> {
    apps.iter()
        .filter_map(|a| {
            let windows: Vec<(isize, String, bool)> = a
                .recent
                .iter()
                .filter(|h| on(**h))
                .filter_map(|h| a.windows.iter().find(|w| w.hwnd == *h))
                .map(|w| (w.hwnd, w.title.clone(), w.minimized))
                .collect();
            if windows.is_empty() {
                return None;
            }
            Some(Entry {
                key: a.key.clone(),
                exe: a.exe.clone(),
                name: a.name.clone(),
                active: windows.iter().any(|(h, _, min)| *h == active && !min),
                attention: windows.iter().any(|(h, _, _)| flashing.contains(h)),
                windows,
            })
        })
        .collect()
}

/// The displays that get a dock: all but the main dock's (all when it is not known yet: none).
pub fn other_displays(all: &[Monitor], main: Option<Rect>) -> Vec<Monitor> {
    let Some(main) = main else { return Vec::new() };
    all.iter().filter(|m| m.bounds != main).copied().collect()
}

/// Where a dock of `width` × `height` physical px sits on a display's work area: `margin` above
/// its bottom, along it as the main dock is aligned.
pub fn place(work: Rect, width: i32, height: i32, margin: i32, align: TAlign) -> (i32, i32) {
    let x = match align {
        TAlign::Left => work.left + margin,
        TAlign::Right => work.right - margin - width,
        TAlign::Center => work.left + (work.width() - width) / 2,
    };
    (x.max(work.left), work.bottom - margin - height)
}

struct Dock {
    monitor: Monitor,
    window: Window,
    /// The content's size in logical px (0: nothing to show).
    size: Rc<Cell<(f32, f32)>>,
    cloaked: Cell<bool>,
    /// Where it was last placed (physical px), so window moves do not place it again.
    placed: Cell<(i32, i32, i32, i32)>,
}

/// Hidden through DWM, not ShowWindow: the window stays "visible", so it keeps rendering as its
/// apps change (a hidden window waits until it shows), but draws nothing and takes no input.
fn cloak(window: &Window, on: bool) {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DWMWA_EXCLUDED_FROM_PEEK, DwmSetWindowAttribute};
    let v = BOOL(on as i32);
    let peek = BOOL(1);
    unsafe {
        let _ = DwmSetWindowAttribute(window.hwnd(), DWMWA_CLOAK, &v as *const BOOL as *const _, 4);
        let _ = DwmSetWindowAttribute(
            window.hwnd(),
            DWMWA_EXCLUDED_FROM_PEEK,
            &peek as *const BOOL as *const _,
            4,
        );
    }
}

thread_local! {
    static DOCKS: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
    static POLLER: RefCell<Option<Unsub>> = const { RefCell::new(None) };
    static STARTED: Cell<bool> = const { Cell::new(false) };
    static RESYNC: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
}

/// Follows the setting and the displays from now on (app.rs calls this once the dock is attached).
pub fn start() {
    if STARTED.with(|s| s.replace(true)) {
        return;
    }
    std::mem::forget(config::on_config_saved(sync));
    std::mem::forget(on_shell_event(|e| match e {
        // Displays come and go, or change their work area: once things settle.
        ShellEvent::Display | ShellEvent::ExplorerRestarted => resync(),
        ShellEvent::Setting { action, .. } if *action == SPI_SETWORKAREA => resync(),
        ShellEvent::Foreground { .. } | ShellEvent::Fullscreen { .. } | ShellEvent::Moved { .. } => show_all(),
        _ => {}
    }));
    sync();
}

fn resync() {
    RESYNC.with(rt::clear_slot);
    let t = rt::set_timeout(600, || {
        RESYNC.with(|r| r.set(None));
        sync();
    });
    RESYNC.with(|r| r.set(Some(t)));
}

/// The same display (its work area or scale may have changed).
fn same_display(a: &Monitor, b: &Monitor) -> bool {
    a.bounds == b.bounds
}

/// Opens a dock on each other display while the setting is on; closes the rest.
fn sync() {
    let on = config::get(|c| c.secondary_docks);
    let main = DockWindow::handle().map(|h| monitor_of(h).0);
    let wanted = if on {
        other_displays(&monitors(), main)
    } else {
        Vec::new()
    };
    let gone: Vec<Dock> = DOCKS.with(|d| {
        let mut docks = d.borrow_mut();
        let (keep, gone): (Vec<Dock>, Vec<Dock>) = docks
            .drain(..)
            .partition(|dock| wanted.iter().any(|m| same_display(m, &dock.monitor)));
        *docks = keep;
        // A display that stays may have a new work area: placed anew there.
        for dock in docks.iter_mut() {
            if let Some(m) = wanted.iter().find(|m| same_display(m, &dock.monitor)) {
                dock.monitor = *m;
                dock.placed.set((0, 0, 0, 0));
            }
        }
        gone
    });
    for dock in gone {
        dock.window.close();
    }
    for m in wanted {
        if DOCKS.with(|d| d.borrow().iter().any(|dock| same_display(&dock.monitor, &m))) {
            continue;
        }
        if let Some(dock) = open_dock(m) {
            DOCKS.with(|d| d.borrow_mut().push(dock));
        }
    }
    // The window list keeps every display while these docks show (services/windows.rs).
    let any = DOCKS.with(|d| !d.borrow().is_empty());
    POLLER.with(|p| {
        let mut p = p.borrow_mut();
        if any && p.is_none() {
            *p = Some(windows_poller());
        } else if !any && let Some(off) = p.take() {
            off();
        }
    });
    crate::services::windows::schedule_refresh();
    show_all();
}

fn open_dock(monitor: Monitor) -> Option<Dock> {
    let size = Rc::new(Cell::new((0.0f32, 0.0f32)));
    let report = {
        let size = size.clone();
        Rc::new(move |w: f32, h: f32| {
            if size.get() != (w, h) {
                size.set((w, h));
                rt::set_timeout(0, show_all);
            }
        })
    };
    let bounds = monitor.bounds;
    let window = open(
        WindowOptions {
            title: SECONDARY_TITLE.into(),
            x: monitor.work.left,
            y: monitor.work.bottom - 80,
            width: 400,
            height: 80,
            topmost: true,
            tool: true,
            no_activate: true,
            visible: true,
            ..Default::default()
        },
        move || dock_view(bounds, report.clone()),
    );
    match window {
        Ok(window) => {
            // Cloaked before its first paint, until it knows its size.
            cloak(&window, true);
            Some(Dock {
                monitor,
                window,
                size,
                cloaked: Cell::new(true),
                placed: Cell::new((0, 0, 0, 0)),
            })
        }
        Err(error) => {
            elog!("[secondary] dock window: {error}");
            None
        }
    }
}

/// Places each dock at the bottom of its display, hidden while it has nothing to show or a
/// full-screen app has its display.
fn show_all() {
    let align = dock_align();
    let margin = config::get(|c| c.bottom_margin) as f32;
    DOCKS.with(|d| {
        for dock in d.borrow().iter() {
            let (w, h) = dock.size.get();
            let hwnd = dock.window.hwnd();
            let hide = w <= 0.0 || h <= 0.0 || fullscreen_app_active(Some(hwnd));
            if !hide {
                let s = dock.monitor.scale;
                let (pw, ph) = ((w * s).ceil() as i32, (h * s).ceil() as i32);
                let (x, y) = place(dock.monitor.work, pw, ph, (margin * s).round() as i32, align);
                if dock.placed.replace((x, y, pw, ph)) != (x, y, pw, ph) {
                    dock.window.set_bounds(x, y, pw, ph);
                }
            }
            if dock.cloaked.replace(hide) != hide {
                cloak(&dock.window, hide);
            }
        }
    });
}

fn hwnd_of(monitor: Rect) -> Option<windows::Win32::Foundation::HWND> {
    DOCKS.with(|d| {
        d.borrow()
            .iter()
            .find(|dock| dock.monitor.bounds == monitor)
            .map(|dock| dock.window.hwnd())
    })
}

/// A click: the app's latest window on this display comes forward, or its windows here minimize
/// when one is in front, as the taskbar's button does.
fn click(entry: &Entry) {
    if entry.active {
        for (h, _, minimized) in &entry.windows {
            if !minimized {
                minimize_window(crate::native::win32::from_key(*h));
            }
        }
    } else if let Some((h, _, _)) = entry.windows.first() {
        focus_window(*h);
    }
}

/// Right-click: the app's windows on this display, a new window, closing them.
fn menu(monitor: Rect, entry: Entry) {
    let Some(owner) = hwnd_of(monitor) else { return };
    let mut items: Vec<PopupItem> = vec![PopupItem::Item(entry.name.clone(), false), PopupItem::Separator];
    let first_window = items.len();
    for (_, title, _) in &entry.windows {
        let title = if title.is_empty() {
            entry.name.clone()
        } else {
            title.clone()
        };
        items.push(PopupItem::Item(title, true));
    }
    items.push(PopupItem::Separator);
    let new_window = items.len();
    items.push(PopupItem::Item("Nowe okno".into(), true));
    let close = items.len();
    items.push(PopupItem::Item(
        if entry.windows.len() > 1 {
            "Zamknij wszystkie okna".into()
        } else {
            "Zamknij okno".into()
        },
        true,
    ));
    // After the click that opened it has been handled: the menu runs its own loop.
    rt::set_timeout(0, move || match popup_menu(owner, &items) {
        Some(i) if i >= first_window && i < first_window + entry.windows.len() => {
            focus_window(entry.windows[i - first_window].0)
        }
        Some(i) if i == new_window => launch(&entry.exe),
        Some(i) if i == close => {
            if entry.windows.len() == desktop_windows(&entry.key) {
                close_app(&entry.key);
            } else {
                for (h, _, _) in &entry.windows {
                    crate::native::win32::close_window(crate::native::win32::from_key(*h));
                }
            }
        }
        _ => {}
    });
}

/// How many windows the app has on every display.
fn desktop_windows(key: &str) -> usize {
    let d = desktop();
    apps_everywhere(&d)
        .iter()
        .find(|a| a.key == key)
        .map_or(0, |a| a.windows.len())
}

fn app_button(monitor: Rect, entry: &Entry, accent: &str) -> El {
    let size = ui::app::icon() as f32;
    let (slot, tile_h) = (ui::app::slot() as f32, ui::tile::height() as f32);
    let icon = match icon_for(&entry.exe, size) {
        Some(px) => crate::ui::image(px, size, size, Fit::Contain).s(|s| s.radius(0)),
        None => view()
            .s(|s| {
                s.w(size)
                    .h(size)
                    .radius(8)
                    .bg("rgba(var(--ink),0.16)")
                    .align(Align::Center)
                    .justify(Justify::Center)
            })
            .child(label(
                entry.name.chars().next().map(String::from).unwrap_or_default(),
                14,
                "var(--text)",
            )),
    };
    let long = device_px(if entry.active || entry.attention { 16.0 } else { 6.0 }, true) as f32;
    let thick = device_px(3.0, false) as f32;
    let color = if entry.attention {
        "#f7630c".to_string()
    } else if entry.active {
        accent.to_string()
    } else {
        "rgba(var(--ink),0.55)".to_string()
    };
    let pill = view()
        .s(|s| {
            s.absolute()
                .bottom(device_px(1.0, false) as f32)
                .left(0)
                .right(0)
                .align(Align::Center)
        })
        .child(view().s(|s| s.w(long).h(thick).radius(thick / 2.0).bg(color.as_str())));
    let (c1, c2) = (entry.clone(), entry.clone());
    let exe = entry.exe.clone();
    pressable()
        .key(entry.key.clone())
        .on_click(move || click(&c1))
        .on_middle_click(move || launch(&exe))
        .on_context_menu(move |_| menu(monitor, c2.clone()))
        .s(|s| {
            s.relative()
                .w(slot)
                .h(tile_h)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .radius(10)
                .group()
        })
        .style(icon_hover(true, true))
        .child(icon)
        .child(pill)
}

/// Development: the dock of display `monitor`, painted by `--dock-capture`.
#[cfg(debug_assertions)]
pub fn capture_view(monitor: Rect) -> El {
    dock_view(monitor, Rc::new(|_, _| {}))
}

/// The view of the dock on display `monitor`: its apps in a row, or nothing.
fn dock_view(monitor: Rect, on_size: Rc<dyn Fn(f32, f32)>) -> El {
    let d: Desktop = desktop();
    let entries = entries_on(apps_everywhere(&d), d.active_hwnd, &d.flashing, |h| {
        monitor_of(crate::native::win32::from_key(h)).0 == monitor
    });
    if entries.is_empty() {
        rt::set_timeout(0, move || on_size(0.0, 0.0));
        return view();
    }
    let accent = crate::services::taskbar_prefs::with(|p| p.accent.clone());
    let opacity = config::get(|c| c.opacity);
    let report = on_size.clone();
    view()
        .s(|s| s.w(crate::ui::pct(100.0)).h(crate::ui::pct(100.0)).align(Align::Start))
        .child(
            row()
                .on_size(move |w, h| report(w, h))
                .s(|s| {
                    s.h(ui::dock::height())
                        .padding(ui::dock::PADDING)
                        .gap(0)
                        .align(Align::Center)
                        .shrink(0)
                        .radius(ui::dock::radius())
                        .bg(dock_background(opacity))
                })
                .children(entries.iter().map(|e| app_button(monitor, e, &accent))),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::windows::AppWindow;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn app(key: &str, windows: &[(isize, bool)]) -> RunningApp {
        RunningApp {
            key: key.into(),
            exe: format!("C:\\{key}.exe"),
            program: String::new(),
            explicit_id: false,
            name: key.into(),
            windows: windows
                .iter()
                .map(|(h, m)| AppWindow {
                    hwnd: *h,
                    title: format!("w{h}"),
                    minimized: *m,
                })
                .collect(),
            recent: windows.iter().rev().map(|(h, _)| *h).collect(),
        }
    }

    #[test]
    fn each_display_lists_the_apps_with_windows_there() {
        // Windows 1–9 on the main display, 10 and up on the second.
        let on_second = |h: isize| h >= 10;
        let apps = vec![
            app("edge", &[(1, false), (11, false)]),
            app("word", &[(2, false)]),
            app("vlc", &[(12, true)]),
        ];
        let list = entries_on(&apps, 11, &[12], on_second);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].key, "edge");
        assert_eq!(list[0].windows, vec![(11, "w11".to_string(), false)]);
        assert!(list[0].active);
        assert_eq!(list[1].key, "vlc");
        assert!(!list[1].active);
        assert!(list[1].attention);
        assert!(entries_on(&apps, 0, &[], |h| h > 100).is_empty());
    }

    #[test]
    fn docks_go_on_the_other_displays_at_the_bottom() {
        let main = Monitor {
            bounds: rect(0, 0, 1920, 1080),
            work: rect(0, 0, 1920, 1032),
            scale: 1.0,
            primary: true,
        };
        let second = Monitor {
            bounds: rect(1920, 0, 4480, 1440),
            work: rect(1920, 0, 4480, 1392),
            scale: 1.5,
            primary: false,
        };
        assert_eq!(other_displays(&[main, second], Some(main.bounds)), vec![second]);
        assert!(other_displays(&[main, second], None).is_empty());
        assert_eq!(place(second.work, 400, 72, 12, TAlign::Center), (3000, 1308));
        assert_eq!(place(second.work, 400, 72, 12, TAlign::Left), (1932, 1308));
        assert_eq!(place(second.work, 400, 72, 12, TAlign::Right), (4068, 1308));
        // Wider than the display: from its left edge.
        assert_eq!(place(rect(0, 0, 300, 700), 400, 50, 8, TAlign::Center).0, 0);
    }
}
