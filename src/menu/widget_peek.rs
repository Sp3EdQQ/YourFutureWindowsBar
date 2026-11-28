//! Port of `src/menu/widget-peek.tsx`: on a side edge the dock draws its widgets minimal (their
//! icon, ring or number); resting the pointer on one shows the whole widget beside the dock, live
//! and clickable, the way the taskbar shows a button's details on hover. It stays while the
//! pointer is on the widget or on the peek.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::config;
use crate::dock::{WIDGET_DRAG, WIDGET_DRAG_PREFIX, dock_ui};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::shell_events::{ShellEvent, on_shell_event, watch_pointer_leave};
use crate::native::win32::{cursor_pos, monitor_at};
use crate::rt::{self, TimerId};
use crate::services::taskbar_prefs::{dock_vertical, on_taskbar_prefs_change};
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{Align, El, view};
use crate::util::Unsub;
use crate::widgets::host::mount_widget;
use crate::widgets::set_full_form;

const TITLE: &str = "WindowsBar Peek";
const DELAY: u64 = 300;
const GAP: f32 = 8.0;

#[derive(Default)]
struct State {
    window: Option<Window>,
    /// The widget the peek shows.
    id: String,
    shown: bool,
    over_peek: bool,
    /// The dock widget under the pointer.
    hovered: String,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    show_timer: Option<TimerId>,
    leave_timer: Option<TimerId>,
    /// Pointer-leave watches of the dock and the peek (by owner window), while the peek is up.
    watching: HashMap<isize, Unsub>,
}

fn clear_timer(slot: &mut Option<TimerId>) {
    if let Some(id) = slot.take() {
        rt::clear(id);
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn peek_view() -> El {
    // This window draws the widget in full.
    set_full_form(true);
    let id = STATE.with(|s| s.borrow().id.clone());
    let instance = config::get(|c| c.widgets.iter().find(|w| w.id == id).cloned());
    let widget = instance.as_ref().and_then(mount_widget);
    view().child(
        view()
            .on_pointer_move(|_| {
                let hwnd = STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.over_peek = true;
                    clear_timer(&mut s.leave_timer);
                    s.window.as_ref().map(|w| w.hwnd().0 as isize)
                });
                watch_leave(hwnd);
            })
            .on_pointer_leave(|| {
                STATE.with(|s| s.borrow_mut().over_peek = false);
                schedule_leave();
            })
            .on_size(|w, h| rt::post(move || resized(w, h)))
            .s(|s| {
                s.align_self(Align::Start)
                    .shrink(0)
                    .padding(6)
                    .radius(14)
                    .bg(crate::theme::menu_background())
                    .border_width(1)
                    .border_color(crate::theme::MENU_RIM)
            })
            .child(widget.map(|w| w.view(false))),
    )
}

fn resized(w: f32, h: f32) {
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.size = (w, h);
        s.shown
    });
    if shown {
        place();
    }
}

fn window() -> Option<Window> {
    if let Some(w) = STATE.with(|s| s.borrow().window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: 480,
            height: 200,
            topmost: true,
            tool: true,
            // Clickable, but it never takes the foreground from the app in use, like the dock.
            no_activate: true,
            visible: false,
            ..Default::default()
        },
        peek_view,
    );
    match made {
        Ok(w) => {
            STATE.with(|s| s.borrow_mut().window = Some(w.clone()));
            Some(w)
        }
        Err(error) => {
            elog!("[widget-peek] {error}");
            None
        }
    }
}

/// Beside the dock, centred on the widget, kept on screen.
fn place() {
    let (win, (w, h), scale, area, id) = STATE.with(|s| {
        let s = s.borrow();
        (s.window.clone(), s.size, s.scale, s.area, s.id.clone())
    });
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 || id.is_empty() {
        return;
    }
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let node = format!("{WIDGET_DRAG_PREFIX}{id}");
    let center = DockWindow::node_center(&node);
    let (x, y) = DockWindow::place_popup(
        Some(&node),
        width,
        height,
        (GAP * scale).round() as i32,
        area,
        center,
        56.0,
    );
    win.set_bounds(x, y, width, height);
}

fn blocked() -> bool {
    super::menu_open() || super::preview_open() || dock_ui().editing || WIDGET_DRAG.with(|d| !d.get().source.is_empty())
}

fn open_peek(id: String) {
    if blocked() || STATE.with(|s| s.borrow().hovered != id) {
        return;
    }
    let Some(win) = window() else { return };
    let (cx, cy) = cursor_pos();
    let (_, work, scale) = monitor_at(cx, cy);
    let switching = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.scale = scale;
        s.area = Some(Area {
            x: work.left,
            y: work.top,
            width: work.width(),
            height: work.height(),
        });
        let switching = s.id != id;
        s.id = id.clone();
        switching
    });
    win.invalidate();
    // A new widget lays out (on_size) before the window moves, so it never shows at the old size.
    rt::set_timeout(if switching { 40 } else { 0 }, move || {
        let ok = STATE.with(|s| {
            let s = s.borrow();
            s.hovered == id && s.id == id
        });
        if !ok || blocked() {
            return;
        }
        STATE.with(|s| s.borrow_mut().shown = true);
        place();
        win.show(true);
    });
}

fn schedule_leave() {
    let t = rt::set_timeout(250, || {
        let (hovered, over) = STATE.with(|s| {
            let s = s.borrow();
            (s.hovered.is_empty(), s.over_peek)
        });
        if hovered && !over {
            hide_peek();
        }
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.leave_timer);
        s.leave_timer = Some(t);
    });
}

/// A pointer that leaves fast (off the screen edge, onto another window) may not deliver the
/// hover-out: while the peek is up the shell events report the pointer moving off the dock or
/// the peek (watched only meanwhile).
fn watch_leave(owner: Option<isize>) {
    let Some(owner) = owner.filter(|o| *o != 0) else {
        return;
    };
    if STATE.with(|s| s.borrow().watching.contains_key(&owner)) {
        return;
    }
    let stop = watch_pointer_leave(owner);
    STATE.with(|s| s.borrow_mut().watching.insert(owner, stop));
}

fn stop_watching() {
    let all: Vec<Unsub> = STATE.with(|s| s.borrow_mut().watching.drain().map(|(_, f)| f).collect());
    for stop in all {
        stop();
    }
}

/// Puts the peek away now (a click on a widget, a menu, the dock leaving the side edge).
pub fn hide_peek() {
    stop_watching();
    let (win, was) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.show_timer);
        clear_timer(&mut s.leave_timer);
        s.hovered.clear();
        s.over_peek = false;
        let was = s.shown;
        s.shown = false;
        (s.window.clone(), was)
    });
    if was && let Some(w) = win {
        w.show(false);
    }
}

pub fn peek_open() -> bool {
    STATE.with(|s| s.borrow().shown)
}

/// The pointer entered (or left) the dock widget `id`; another peek already up switches at once.
pub fn peek_widget(id: &str, over: bool) {
    if !over {
        let mine = STATE.with(|s| s.borrow().hovered == id);
        if !mine {
            return;
        }
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.hovered.clear();
            clear_timer(&mut s.show_timer);
        });
        schedule_leave();
        return;
    }
    // The window of the bar the widget stands on.
    watch_leave(
        DockWindow::bar_of_node(&format!("{WIDGET_DRAG_PREFIX}{id}"))
            .map(|d| d.hwnd())
            .or_else(DockWindow::handle)
            .map(|h| h.0 as isize),
    );
    if STATE.with(|s| s.borrow().hovered == id) {
        return;
    }
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.hovered = id.to_string();
        clear_timer(&mut s.show_timer);
        clear_timer(&mut s.leave_timer);
        s.shown
    });
    let id = id.to_string();
    let t = rt::set_timeout(if shown { 0 } else { DELAY }, move || open_peek(id.clone()));
    STATE.with(|s| s.borrow_mut().show_timer = Some(t));
}

/// Creates the peek window once, hidden, and follows the pointer leaving and the dock's edge.
pub fn init_widget_peek() {
    let _ = window();
    std::mem::forget(on_shell_event(|e| {
        let ShellEvent::PointerLeft { owner } = e else { return };
        let owner = *owner;
        let stop = STATE.with(|s| s.borrow_mut().watching.remove(&owner));
        let Some(stop) = stop else { return };
        stop();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.window.as_ref().is_some_and(|w| w.hwnd().0 as isize == owner) {
                s.over_peek = false;
            } else {
                s.hovered.clear();
            }
        });
        schedule_leave();
    }));
    // The peek belongs to a side-edge dock: the bar moving to the top or bottom puts it away.
    std::mem::forget(on_taskbar_prefs_change(|| {
        if !dock_vertical() {
            hide_peek();
        }
    }));
}
