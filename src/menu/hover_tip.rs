//! Port of `src/menu/hover-tip.tsx`: the small info popup the Windows taskbar shows over the clock,
//! network, volume, battery, language and tray icons: a moment after the pointer rests on one,
//! above the dock, centred on it. It follows its source while up (the clock ticks) and goes on
//! leave, click or a menu.

use std::cell::RefCell;
use std::rc::Rc;

use crate::dock::{WIDGET_DRAG, dock_ui};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::win32::{cursor_pos, monitor_at, mouse_button_down};
use crate::rt::{self, TimerId};
use crate::services::taskbar_prefs::dock_vertical;
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{Align, El, Style, label, view};

const TITLE: &str = "WindowsBar Tip";
const DELAY: u64 = 500;
const GAP: f32 = 8.0;
const PANEL_ID: &str = "hover-tip-panel";

/// What a tip shows: its lines, read again every second while it is up.
pub type TipSource = Rc<dyn Fn() -> Vec<String>>;
/// The physical screen box of a source outside the dock (an icon in the hidden-icons flyout).
pub type AnchorRect = Rc<dyn Fn() -> Option<Area>>;

#[derive(Default)]
struct State {
    window: Option<Window>,
    anchor: String,
    source: Option<TipSource>,
    shown: bool,
    /// The panel's laid-out size (logical px).
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    show_timer: Option<TimerId>,
    leave_timer: Option<TimerId>,
    refresh_timer: Option<TimerId>,
    /// A click puts the tip away until the pointer leaves that node, as on the taskbar.
    dismissed: String,
    anchor_rect: Option<AnchorRect>,
}

thread_local! {
    static LINES: Store<Vec<String>> = Store::new(Vec::new());
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn tip_view() -> El {
    let lines = LINES.with(|l| l.get().clone());
    view().child(
        view()
            .id(PANEL_ID)
            .on_size(|w, h| rt::post(move || resized(w, h)))
            .s(|s| {
                s.align_self(Align::Start)
                    .shrink(0)
                    .gap(3)
                    .padding((7.0, 10.0, 8.0, 10.0))
                    .radius(8)
                    .bg(crate::theme::menu_background())
                    .border_width(1)
                    .border_color(crate::theme::MENU_RIM)
            })
            .children(lines.into_iter().enumerate().map(|(i, line)| {
                label(line, 12, if i == 0 { "var(--text)" } else { "var(--muted)" })
                    .key(i.to_string())
                    .s(Style::nowrap)
            })),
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
            height: 160,
            topmost: true,
            tool: true,
            // A tip never takes the foreground from the app in use.
            no_activate: true,
            visible: false,
            ..Default::default()
        },
        tip_view,
    );
    match made {
        Ok(w) => {
            STATE.with(|s| s.borrow_mut().window = Some(w.clone()));
            Some(w)
        }
        Err(error) => {
            crate::log::write(format_args!("[hover-tip] {error}"));
            None
        }
    }
}

/// The tip window, for screenshots in development.
#[cfg(debug_assertions)]
pub fn window_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    STATE.with(|s| s.borrow().window.as_ref().map(Window::hwnd))
}

/// Creates the tip window once, hidden.
pub fn init_hover_tip() {
    let _ = window();
}

/// Above the dock, centred on the hovered node, kept on screen.
fn place() {
    let (win, (w, h), scale, area, anchor, rect, cursor_x) = STATE.with(|s| {
        let s = s.borrow();
        (
            s.window.clone(),
            s.size,
            s.scale,
            s.area,
            s.anchor.clone(),
            s.anchor_rect.clone(),
            s.cursor_x,
        )
    });
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 {
        return;
    }
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    if let Some(r) = rect.and_then(|f| f()) {
        // Above the flyout icon, centred on it, kept on its screen (below it when there is no room).
        let x = ((r.x as f32 + r.width as f32 / 2.0 - width as f32 / 2.0).max(area.x as f32))
            .min((area.x + area.width - width) as f32)
            .round() as i32;
        let above = r.y - gap - height;
        let y = if above >= area.y { above } else { r.y + r.height + gap };
        win.set_bounds(x, y, width, height);
        return;
    }
    let center = DockWindow::node_center(&anchor).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(Some(&anchor), width, height, gap, area, Some(center), 56.0);
    win.set_bounds(x, y, width, height);
}

fn blocked() -> bool {
    // A tip for an icon inside the flyout shows while that flyout (a dock menu) is open.
    // A held button (a press, the start of a drag) puts tips away, as the taskbar's tooltips go on
    // button down.
    let has_rect = STATE.with(|s| s.borrow().anchor_rect.is_some());
    (!has_rect && super::menu_open())
        || super::preview_open()
        || dock_ui().editing
        || WIDGET_DRAG.with(|d| !d.get().source.is_empty())
        || mouse_button_down()
}

fn read(get: &TipSource) -> Vec<String> {
    crate::rt::guard("hover-tip", || get())
        .unwrap_or_default()
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect()
}

fn show_tip(id: &str, get: TipSource) {
    if blocked() || STATE.with(|s| s.borrow().anchor != id) {
        return;
    }
    let lines = read(&get);
    if lines.is_empty() {
        return;
    }
    let Some(win) = window() else { return };
    let (cx, cy) = cursor_pos();
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
        s.source = Some(get);
    });
    LINES.with(|l| l.set(lines));
    // Laid out now, before placing, so it never flashes at the old size.
    win.render_now();
    if let Some(r) = win.rect_of(PANEL_ID) {
        STATE.with(|s| s.borrow_mut().size = (r.w, r.h));
    }
    STATE.with(|s| s.borrow_mut().shown = true);
    place();
    win.show(true);
    win.render_now();
    start_refresh();
}

fn close() {
    stop_refresh();
    let (win, shown) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.source = None;
        s.anchor_rect = None;
        let shown = std::mem::take(&mut s.shown);
        (s.window.clone(), shown)
    });
    if shown && let Some(w) = win {
        w.show(false);
    }
}

fn clear_timers(s: &mut State) {
    if let Some(t) = s.show_timer.take() {
        rt::clear(t);
    }
    if let Some(t) = s.leave_timer.take() {
        rt::clear(t);
    }
}

/// Puts the tip away now (a click, a menu); it stays away until the pointer leaves that node.
pub fn hide_tip() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timers(&mut s);
        if !s.anchor.is_empty() {
            s.dismissed = std::mem::take(&mut s.anchor);
        }
    });
    close();
}

/// The pointer entered (or left) a node with a tip. Another tip already up switches at once.
pub fn hover_tip(id: &str, get: TipSource, hovered: bool) {
    hover_tip_at(id, get, hovered, None);
}

/// hover_tip for something drawn outside the dock window (the hidden-icons flyout): `rect` gives
/// its physical screen box, and the tip goes above it, as Windows shows the tooltips of overflow
/// icons.
pub fn hover_tip_at(id: &str, get: TipSource, hovered: bool, rect: Option<AnchorRect>) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !hovered {
            if s.dismissed == id {
                s.dismissed.clear();
            }
            if s.anchor != id {
                return;
            }
            if let Some(t) = s.show_timer.take() {
                rt::clear(t);
            }
            s.anchor.clear();
            // A short grace: moving onto the next icon switches the tip instead of closing it.
            s.leave_timer = Some(rt::set_timeout(150, close));
            return;
        }
        if s.anchor == id || s.dismissed == id {
            return;
        }
        clear_timers(&mut s);
        s.anchor = id.to_string();
        s.anchor_rect = rect;
        let delay = if s.shown { 0 } else { DELAY };
        let id = id.to_string();
        s.show_timer = Some(rt::set_timeout(delay, move || {
            STATE.with(|s| s.borrow_mut().show_timer = None);
            show_tip(&id, get);
        }));
    });
}

/// Keeps the text current while the tip is up (the minute turning, the volume) and puts it away
/// for menus and drags. Runs only while shown; it repaints only when the text changed.
fn start_refresh() {
    if STATE.with(|s| s.borrow().refresh_timer.is_some()) {
        return;
    }
    let id = rt::set_interval(1000, || {
        let (shown, source) = STATE.with(|s| (s.borrow().shown, s.borrow().source.clone()));
        let Some(source) = source.filter(|_| shown) else {
            stop_refresh();
            return;
        };
        if blocked() {
            hide_tip();
            return;
        }
        let lines = read(&source);
        if lines.is_empty() {
            hide_tip();
            return;
        }
        LINES.with(|l| {
            if *l.get() != lines {
                l.set(lines);
            }
        });
    });
    STATE.with(|s| s.borrow_mut().refresh_timer = Some(id));
}

fn stop_refresh() {
    if let Some(t) = STATE.with(|s| s.borrow_mut().refresh_timer.take()) {
        rt::clear(t);
    }
}

/// Wraps a part of a widget with its hover tip (`<HoverTip>`). `id` must be unique in the dock (it
/// anchors the popup); `disabled` (the gallery preview) draws the child as is. On a side edge a
/// widget's details are its hover peek, so only the taskbar's own items (`side_full`: tray and
/// status icons) keep their tips there.
pub fn with_hover_tip(child: El, id: &str, tip: TipSource, disabled: bool, side_full: bool) -> El {
    if disabled || (dock_vertical() && !side_full) {
        return child;
    }
    let (enter, leave) = (id.to_string(), id.to_string());
    let (t1, t2) = (tip.clone(), tip);
    view()
        .id(id)
        .on_pointer_move(move |_| hover_tip(&enter, t1.clone(), true))
        .on_pointer_leave(move || hover_tip(&leave, t2.clone(), false))
        .s(|s| s.row().align(Align::Center).shrink(0))
        .child(child)
}
