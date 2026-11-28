//! The second bar: a bar of widgets along the screen edge opposite the dock's (at the top when the
//! dock is at the bottom), for more widgets than the dock has room for. Switched on in the
//! settings ("Drugi pasek") or by moving a widget there from its menu. It is a window of its own,
//! with its own AppBar strip when the dock reserves one, drawn by the dock's view
//! (`dock_view(Bar::Second, ..)`); it takes the dock's look and mode, and hides with it (full
//! screen, the shortcut, auto-hide). It never touches Windows' taskbar: that stays the dock's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::config;
use crate::native::dock_window::{Bar, DockWindow, DockWindowOptions};
use crate::native::win32::window_rect;
use crate::services::taskbar_prefs::{Edge, dock_edge};
use crate::ui::window::{Window, WindowOptions, open};

pub const SECOND_TITLE: &str = "WindowsBar Second Bar";

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
    /// The size the view reported before the window was attached.
    static PENDING: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
    static APPLIED: Cell<Option<DockWindowOptions>> = const { Cell::new(None) };
}

/// The screen edge across from `edge`.
pub fn opposite(edge: Edge) -> Edge {
    match edge {
        Edge::Bottom => Edge::Top,
        Edge::Top => Edge::Bottom,
        Edge::Left => Edge::Right,
        Edge::Right => Edge::Left,
    }
}

/// The second bar's edge: across from the dock's.
pub fn second_edge() -> Edge {
    opposite(dock_edge())
}

/// The dock's options, on the other edge, one row thick.
fn native_options() -> DockWindowOptions {
    DockWindowOptions {
        edge: second_edge(),
        rows: 1,
        strip_overlap: 0.0,
        ..crate::app::native_options()
    }
}

/// Opens or closes the second bar as the settings say, and passes it new options (app.rs calls
/// this once the dock is attached, and on every saved change and taskbar setting).
pub fn sync() {
    let on = config::get(|c| c.second_bar);
    let open_now = WINDOW.with(|w| w.borrow().is_some());
    match (on, open_now) {
        (true, false) => open_bar(),
        (false, true) => close_bar(),
        (true, true) => {
            let next = native_options();
            if APPLIED.with(Cell::get) != Some(next) {
                APPLIED.with(|a| a.set(Some(next)));
                if let Some(d) = DockWindow::second() {
                    d.update(next);
                }
            }
        }
        (false, false) => {}
    }
}

fn open_bar() {
    // On the dock's monitor: the window opens where the dock is, then moves to its edge.
    let Some(dock) = DockWindow::current() else { return };
    let r = window_rect(dock.hwnd());
    let on_size = Rc::new(|w: f32, h: f32| match DockWindow::second() {
        Some(d) => d.set_content_size(w, h),
        None => PENDING.with(|p| p.set(Some((w, h)))),
    });
    let window = match open(
        WindowOptions {
            title: SECOND_TITLE.into(),
            x: r.left,
            y: r.top,
            width: 1200,
            height: 90,
            topmost: true,
            tool: true,
            // As the dock: a click leaves the foreground with the app in use.
            no_activate: true,
            visible: true,
            ..Default::default()
        },
        move || super::view::dock_view(Bar::Second, on_size.clone(), Rc::new(crate::app::open_bar_menu)),
    ) {
        Ok(w) => w,
        Err(error) => {
            elog!("[second bar] window: {error}");
            return;
        }
    };
    WINDOW.with(|w| *w.borrow_mut() = Some(window.clone()));
    let options = native_options();
    APPLIED.with(|a| a.set(Some(options)));
    let bar = DockWindow::attach_second(window, options);
    if let Some((w, h)) = PENDING.with(Cell::take) {
        bar.set_content_size(w, h);
    }
    // Hidden as the dock is now: over a full-screen app, by the shortcut, or slid away.
    bar.check_fullscreen();
    if dock.hidden_by_user() {
        bar.toggle_hidden_by_user();
    }
    if crate::native::auto_hide::hidden() {
        bar.set_auto_cloak(true);
    }
}

fn close_bar() {
    if let Some(d) = DockWindow::second() {
        d.dispose();
    }
    APPLIED.with(|a| a.set(None));
    PENDING.with(|p| p.set(None));
    if let Some(w) = WINDOW.with(|w| w.borrow_mut().take()) {
        w.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposite_edges() {
        assert_eq!(opposite(Edge::Bottom), Edge::Top);
        assert_eq!(opposite(Edge::Top), Edge::Bottom);
        assert_eq!(opposite(Edge::Left), Edge::Right);
        assert_eq!(opposite(Edge::Right), Edge::Left);
    }
}
