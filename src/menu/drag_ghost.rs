//! Port of `src/menu/drag-ghost.tsx`: the icon that follows the pointer while a tray icon is
//! dragged between the taskbar and the hidden-icons flyout, as Windows 11 draws the dragged icon
//! under the pointer. The flyout and the dock are separate windows, so the drag image lives in a
//! window of its own: never activated (a focus change would cancel the drag), moved on every
//! drag move.
//!
//! Nothing may blink on the way: the copy first shows exactly over the icon it lifts (same place,
//! same size, fully opaque) and only then (`drag_ghost_ready`) may the original go; on the drop it
//! stays up until the icon is drawn where it landed (`end_drag_ghost` after the owner's render).

use std::cell::RefCell;
use std::rc::Rc;

use crate::native::dock_window::Area;
use crate::native::win32::{cursor_pos, monitor_at, raise_topmost};
use crate::rt::{self, TimerId};
use crate::ui::image::Pixels;
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{Align, Easing, El, Fit, Justify, MotionValues, Prop, Transform, image, view};

const TITLE: &str = "WindowsBar Drag";
/// The window's logical side: the icon plus room for its lift.
const BOX: f32 = 40.0;
/// Frames for the copy to be on screen before the original is hidden (two at 60 Hz).
const SHOWN_MS: u64 = 34;

#[derive(Clone, Default)]
struct Ghost {
    image: Option<Rc<Pixels>>,
    size: f32,
    n: u64,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    scale: f32,
    active: bool,
    visible: bool,
    /// From the pointer to the icon's centre when it was picked up (physical px), kept all along.
    offset: (i32, i32),
    ready_timer: Option<TimerId>,
    hide_timer: Option<TimerId>,
    /// The z-order is set when shown and when a topmost window opened over it, not on every move.
    needs_raise: bool,
}

thread_local! {
    static GHOST: RefCell<Ghost> = RefCell::new(Ghost::default());
    /// The copy is on screen over the icon: the owner may hide the original now.
    static READY: Store<bool> = Store::new(false);
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn clear_timer(slot: &mut Option<TimerId>) {
    if let Some(id) = slot.take() {
        rt::clear(id);
    }
}

/// Whether the copy is up over the lifted icon (read in a render: it re-renders on change).
pub fn drag_ghost_ready() -> bool {
    READY.with(|r| *r.get())
}

fn set_ready(on: bool) {
    READY.with(|r| r.update_if_changed(|v| *v = on));
}

fn ghost_view() -> El {
    let g = GHOST.with(|g| g.borrow().clone());
    let content = g.image.map(|px| {
        // Starts as the icon itself, then (once the original is hidden) lifts a little under the pointer.
        view()
            .key(g.n.to_string())
            .motion_from(MotionValues::new().transform(Transform::scale(1.0)))
            .s(|s| {
                s.transform(Transform::scale(1.12)).transition_with(
                    Prop::Transform,
                    200.0,
                    (SHOWN_MS + 10) as f32,
                    Easing::EaseOut,
                )
            })
            .child(image(px, g.size, g.size, Fit::Contain).s(|s| s.radius(0)))
    });
    view()
        .s(|s| s.flex(1).align(Align::Center).justify(Justify::Center))
        .child(content)
}

fn window() -> Option<Window> {
    if let Some(w) = STATE.with(|s| s.borrow().window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: BOX as i32,
            height: BOX as i32,
            topmost: true,
            tool: true,
            no_activate: true,
            visible: false,
            ..Default::default()
        },
        ghost_view,
    );
    match made {
        Ok(w) => {
            STATE.with(|s| s.borrow_mut().window = Some(w.clone()));
            Some(w)
        }
        Err(error) => {
            elog!("[drag-ghost] {error}");
            None
        }
    }
}

fn place() {
    let (win, scale, (ox, oy)) = STATE.with(|s| {
        let s = s.borrow();
        (s.window.clone(), s.scale, s.offset)
    });
    let Some(win) = win else { return };
    let side = (BOX * scale).round() as i32;
    let (px, py) = cursor_pos();
    // Where the icon was picked up, relative to the pointer, so it never jumps off its slot. The
    // drag keeps the mouse capture in its own window and its targets are found by position, so this
    // window being under the pointer changes nothing.
    let (cx, cy) = (px + ox, py + oy);
    win.set_bounds(cx - side / 2, cy - side / 2, side, side);
    raise();
}

fn raise() {
    let hwnd = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !s.needs_raise {
            return None;
        }
        s.needs_raise = false;
        s.window.as_ref().map(Window::hwnd)
    });
    if let Some(h) = hwnd {
        raise_topmost(h);
    }
}

/// Another topmost window (the flyout the arrow opens under a drag) came up: keep the copy above it.
pub fn raise_drag_ghost() {
    let visible = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.visible {
            s.needs_raise = true;
        }
        s.visible
    });
    if visible {
        raise();
    }
}

/// A drag began: the icon `px` (logical `size` px), now at `rect` on screen (physical px; its
/// centre is where the copy appears), is lifted under the pointer.
pub fn start_drag_ghost(px: Option<Rc<Pixels>>, size: f32, rect: Option<Area>) {
    let Some(px) = px else { return };
    let Some(win) = window() else { return };
    let (cx, cy) = cursor_pos();
    // The scale of the screen under the pointer, so the window is sized right at once.
    let (_, _, scale) = monitor_at(cx, cy);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.hide_timer);
        clear_timer(&mut s.ready_timer);
        s.active = true;
        s.scale = scale;
        s.offset = rect.map_or((0, 0), |r| (r.x + r.width / 2 - cx, r.y + r.height / 2 - cy));
        s.needs_raise = true;
        s.visible = true;
    });
    set_ready(false);
    GHOST.with(|g| {
        let mut g = g.borrow_mut();
        g.image = Some(px);
        g.size = size;
        g.n += 1;
    });
    win.invalidate();
    place();
    win.show(true);
    let t = rt::set_timeout(SHOWN_MS, || {
        if STATE.with(|s| s.borrow().active) {
            set_ready(true);
        }
    });
    STATE.with(|s| s.borrow_mut().ready_timer = Some(t));
}

/// The pointer moved during the drag.
pub fn move_drag_ghost() {
    if STATE.with(|s| s.borrow().active) {
        place();
    }
}

fn hide() {
    let win = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.visible = false;
        s.window.clone()
    });
    set_ready(false);
    GHOST.with(|g| g.borrow_mut().image = None);
    if let Some(w) = win {
        w.show(false);
        w.invalidate();
    }
}

/// The drag ended. The copy stays where it was released for `after` ms (or until the next call
/// with 0): long enough for the icon to be drawn where it landed, so the two never both miss a frame.
pub fn end_drag_ghost(after: u64) {
    let visible = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !s.visible {
            return false;
        }
        s.active = false;
        clear_timer(&mut s.ready_timer);
        clear_timer(&mut s.hide_timer);
        true
    });
    if !visible {
        return;
    }
    if after > 0 {
        let t = rt::set_timeout(after, hide);
        STATE.with(|s| s.borrow_mut().hide_timer = Some(t));
    } else {
        hide();
    }
}

/// `end_drag_ghost` after the usual two frames.
pub fn end_drag_ghost_soon() {
    end_drag_ghost(SHOWN_MS);
}

/// Creates the ghost window once, hidden.
pub fn init_drag_ghost() {
    let _ = window();
}
