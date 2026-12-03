//! Port of `src/menu/dock-menu.tsx`: the dock's popup menu, a window of its own drawn like the
//! Windows 11 shell's menus (a title row, sections, Fluent glyphs), or a grid of icons like the
//! hidden-icons flyout. Opens beside the dock at the pointer; a click elsewhere, another window
//! coming to the front or Esc closes it, and the window that had the keyboard gets it back.
//! Grid items with a `drag` can be dragged out of the menu (the tray's hidden icons).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::HWND;

use super::{Menu, MenuItem};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::shell_events::{ShellEvent, on_shell_event, watch_menu_popups};
use crate::native::win32::{
    activate_desktop, activate_window, cursor_pos, foreground_window, is_window_visible, monitor_at,
    popup_menu_visible, window_pid,
};
use crate::rt::{self, TimerId};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, on_any_press, open};
use crate::ui::{Align, El, Fit, Justify, StateStyle, Transform, column, image, label, pressable, row, view};
use crate::util::Unsub;

const MENU_TITLE: &str = "WindowsBar Menu";
const PANEL_WIDTH: f32 = 288.0;
const PANEL_ID: &str = "dock-menu-panel";
const VK_ESCAPE: u32 = 0x1b;

/// A grid panel's layout (logical px): what is drawn and where an open grid's cells are on screen
/// (grid_cell_rect) both come from here.
#[derive(Clone, Copy)]
struct Grid {
    /// The panel's rim (border); it takes room in the layout, outside the padding.
    rim: f32,
    padding: f32,
    cell: f32,
    gap: f32,
    columns: usize,
    /// The icon drawn in the middle of each cell.
    icon: f32,
    cell_radius: f32,
    panel_radius: f32,
}

impl Grid {
    const DEFAULT: Grid = Grid {
        rim: 1.0,
        padding: 8.0,
        cell: 40.0,
        gap: 4.0,
        columns: 5,
        icon: 20.0,
        cell_radius: 8.0,
        panel_radius: 14.0,
    };
    /// `Menu::small_icons`: as compact as Windows' hidden-icons flyout.
    const SMALL: Grid = Grid {
        rim: 1.0,
        padding: 6.0,
        cell: 32.0,
        gap: 2.0,
        columns: 5,
        icon: 16.0,
        cell_radius: 6.0,
        panel_radius: 10.0,
    };

    fn of(menu: &Menu) -> Grid {
        if menu.small_icons { Grid::SMALL } else { Grid::DEFAULT }
    }
}

struct State {
    window: Option<Window>,
    /// Bumped on every open and close: an action that opened another menu keeps it open.
    opening: u64,
    shown: bool,
    /// Device px per logical px of the screen the menu opens on.
    scale: f32,
    area: Area,
    /// Where the menu opens along the dock (physical px): the pointer.
    anchor_x: i32,
    /// Where the open menu sits, in physical screen px.
    bounds: Area,
    /// The size the panel last laid out at (logical px).
    size: (f32, f32),
    /// The dock node (id) whose press opened the menu that is open, for the light dismiss.
    anchor: Option<String>,
    /// The foreground window when the open menu took the focus.
    previous: Option<HWND>,
    /// The last grid click, for double clicks: the item's index and when.
    last_grid_click: Option<(usize, Instant)>,
}

thread_local! {
    static MENU: Store<Option<Rc<Menu>>> = Store::new(None);
    static STATE: RefCell<State> = const { RefCell::new(State {
        window: None,
        opening: 0,
        shown: false,
        scale: 1.0,
        area: Area { x: 0, y: 0, width: 1920, height: 1080 },
        anchor_x: 0,
        bounds: Area { x: 0, y: 0, width: 0, height: 0 },
        size: (PANEL_WIDTH, 200.0),
        anchor: None,
        previous: None,
        last_grid_click: None,
    }) };
    static CREATING: Cell<bool> = const { Cell::new(false) };
    static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
}

/// The menu held open while an app answers a right-click on one of its items with its own menu.
struct Hold {
    owner: u32,
    /// The app's standard context menu has shown.
    seen: bool,
    until: Instant,
    settle: Option<TimerId>,
    grace: Option<TimerId>,
    off: Vec<Unsub>,
}

fn stop_hold() {
    let Some(h) = HOLD.with(|h| h.borrow_mut().take()) else {
        return;
    };
    for t in [h.settle, h.grace].into_iter().flatten() {
        rt::clear(t);
    }
    for off in h.off {
        off();
    }
}

fn holding() -> bool {
    HOLD.with(|h| h.borrow().is_some())
}

fn check_hold() {
    if spec().is_none() || !holding() {
        stop_hold();
        return;
    }
    if popup_menu_visible() {
        HOLD.with(|h| h.borrow_mut().as_mut().map(|h| h.seen = true));
        return;
    }
    let (owner, seen, until) = HOLD
        .with(|h| h.borrow().as_ref().map(|h| (h.owner, h.seen, h.until)))
        .unwrap_or((0, true, Instant::now()));
    // No standard menu yet: the app may still be building it, or draws a custom one.
    if !seen && Instant::now() < until {
        return;
    }
    let fg = foreground_window();
    let pid = fg.map_or(0, window_pid);
    if pid == std::process::id() {
        stop_hold();
        if let Some(w) = STATE.with(|s| s.borrow().window.clone()) {
            w.activate();
        }
    } else if fg.is_some_and(|f| pid == owner && (!seen || !is_window_visible(f))) {
        // Menu dismissed without a choice (or a custom menu still up): stay open.
    } else {
        close_dock_menu();
    }
}

/// Keeps the menu open while an app answers a right-click on one of its items with its own context
/// menu, as the Windows tray overflow does. The menu loses the focus to that context menu, so the
/// light dismiss waits until the context menu is gone and the foreground has moved on to something
/// other than the owner's hidden menu window (or back to the dock).
pub fn hold_dock_menu(owner_pid: u32) {
    stop_hold();
    if spec().is_none() {
        return;
    }
    // A menu closing and the foreground moving on arrive as a burst: decide once it settles.
    let soon = || {
        HOLD.with(|h| {
            if let Some(h) = h.borrow_mut().as_mut() {
                if let Some(t) = h.settle.take() {
                    rt::clear(t);
                }
                h.settle = Some(rt::set_timeout(50, check_hold));
            }
        })
    };
    let events = on_shell_event(move |e| match e {
        ShellEvent::MenuPopup { start } => {
            if *start {
                HOLD.with(|h| h.borrow_mut().as_mut().map(|h| h.seen = true));
            }
            soon();
        }
        ShellEvent::Foreground { .. } => soon(),
        _ => {}
    });
    HOLD.with(|h| {
        *h.borrow_mut() = Some(Hold {
            owner: owner_pid,
            seen: false,
            until: Instant::now() + std::time::Duration::from_millis(1500),
            settle: None,
            // The grace period an app gets to show its menu.
            grace: Some(rt::set_timeout(1500, check_hold)),
            off: vec![watch_menu_popups(), events],
        })
    });
}

fn spec() -> Option<Rc<Menu>> {
    MENU.with(|m| m.get().clone())
}

/// The icon names the dock's menus use, as their Segoe Fluent Icons characters.
fn named(name: &str) -> Option<u32> {
    Some(match name {
        "plus" => 0xe710,
        "folder" => 0xe8b7,
        "x" => 0xe711,
        "settings" => 0xe713,
        "bell" => 0xea8f,
        "search" => 0xe721,
        "star" => 0xe734,
        "info" => 0xe946,
        "play" => 0xe768,
        "pause" => 0xe769,
        "chevron-right" => 0xe76c,
        "chevron-left" => 0xe76b,
        "skip-forward" => 0xe893,
        "skip-back" => 0xe892,
        "download" => 0xe896,
        "check" => 0xe73e,
        _ => return None,
    })
}

/// A Fluent glyph string (one private-use character) or a name, as its code point.
fn glyph_code(icon: &str) -> Option<u32> {
    let mut chars = icon.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c as u32 >= 0xe000 => Some(c as u32),
        _ => named(icon),
    }
}

fn glyph_box(code: u32, size: f32, color: &str) -> El {
    view()
        .s(|s| {
            s.w(size)
                .h(size)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
        })
        .child(super::fluent_glyph(code, size, color))
}

fn item_icon(item: &MenuItem, color: &str, size: f32) -> El {
    if let Some(px) = &item.image {
        return image(px.clone(), size, size, Fit::Contain).s(|s| s.radius(0).shrink(0));
    }
    match item.icon.as_deref().and_then(glyph_code) {
        Some(code) => glyph_box(code, size, color),
        // Names Windows has no glyph for: Lucide outline icons.
        None => match item.icon.as_deref() {
            Some(name) => crate::ui::lucide::icon(name, size, color, 2.0),
            None => view().s(|s| s.w(size).h(size).shrink(0)),
        },
    }
}

/// Runs a menu action, then closes the menu unless the action opened another one. The action runs
/// first: while the menu is in front, this process may still hand the foreground to what it opens.
fn run_then_close(f: &dyn Fn()) {
    let before = STATE.with(|s| s.borrow().opening);
    crate::rt::guard("menu", f);
    if STATE.with(|s| s.borrow().opening) == before {
        close_dock_menu();
    }
}

fn menu_row(item: &MenuItem) -> El {
    let color = if item.danger { ui::DANGER } else { ui::TEXT };
    if let Some(trailing) = &item.trailing {
        // The jump list's pin button: beside the row, not inside it, so its click is its own.
        let mut plain = item.clone();
        plain.trailing = None;
        let on = trailing.on_select.clone();
        let code = glyph_code(&trailing.icon).unwrap_or(0xe718);
        return row()
            .s(|s| s.align(Align::Center).gap(2))
            .child(view().s(|s| s.flex(1).min_w(0)).child(menu_row(&plain)))
            .child(
                pressable()
                    .on_click(move || crate::rt::guard("menu", || on()).unwrap_or_default())
                    .s(|s| {
                        s.w(30)
                            .h(34)
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .radius(8)
                            .cursor(crate::ui::Cursor::Pointer)
                            .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                            .active(StateStyle::new().bg("rgba(var(--ink),0.12)"))
                    })
                    .child(glyph_box(code, 14.0, ui::MUTED)),
            );
    }
    let select = item.on_select.clone();
    let mut el = pressable().on_click(move || run_then_close(&*select));
    if let Some(f) = item.on_context_menu.clone() {
        el = el.on_context_menu(move |_| run_then_close(&*f));
    }
    let hover = if item.danger {
        "rgba(var(--bad),0.14)"
    } else {
        "rgba(var(--ink),0.08)"
    };
    el.s(|s| {
        s.row()
            .align(Align::Center)
            .gap(10)
            .h(34)
            .padding((0.0, 10.0))
            .radius(8)
            .cursor(crate::ui::Cursor::Pointer)
            .hover(StateStyle::new().bg(hover))
            .active(StateStyle::new().bg("rgba(var(--ink),0.12)"))
    })
    .child(item_icon(item, if item.danger { color } else { ui::MUTED }, 16.0))
    .child(label(item.label.clone(), 13, color).s(|s| s.flex(1).nowrap().ellipsis().clip()))
}

fn grid_cell(item: &MenuItem, index: usize, g: Grid) -> El {
    let select = item.on_select.clone();
    let double = item.on_double_select.clone();
    let mut el = pressable().on_click(move || {
        let now = Instant::now();
        let again = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let again = s
                .last_grid_click
                .is_some_and(|(i, at)| i == index && now.duration_since(at).as_millis() < 450);
            s.last_grid_click = if again { None } else { Some((index, now)) };
            again
        });
        // Clicks do not close a grid menu.
        match (&double, again) {
            (Some(d), true) => crate::rt::guard("menu", || d()),
            _ => crate::rt::guard("menu", || select()),
        };
    });
    if let Some(f) = item.on_context_menu.clone() {
        el = el.on_context_menu(move |_| crate::rt::guard("menu", || f()).unwrap_or_default());
    }
    if let Some(f) = item.on_hover.clone() {
        el = el.on_hover(move |h| f(h));
    }
    if let Some(d) = item.drag.clone() {
        el = el.draggable().on_drag_end(move |cancelled| (d.end)(cancelled));
        if let Some(f) = item.drag.as_ref().and_then(|d| d.start.clone()) {
            el = el.on_drag_start(move |_| f());
        }
        if let Some(f) = item.drag.as_ref().and_then(|d| d.moved.clone()) {
            el = el.on_drag_move(move |_| f());
        }
    }
    el.s(|s| {
        s.w(g.cell)
            .h(g.cell)
            .radius(g.cell_radius)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(crate::ui::Cursor::Pointer)
            .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
            .active(
                StateStyle::new()
                    .bg("rgba(var(--ink),0.12)")
                    .transform(Transform::scale(0.94)),
            )
    })
    .child(item_icon(item, ui::MUTED, g.icon))
}

fn grid_panel(spec: &Menu) -> El {
    let g = Grid::of(spec);
    let items: Vec<&MenuItem> = spec.sections.iter().flatten().collect();
    let rows = items.chunks(g.columns).enumerate().map(|(r, chunk)| {
        row().key(r.to_string()).s(|s| s.gap(g.gap)).children(
            chunk
                .iter()
                .enumerate()
                .map(|(c, item)| grid_cell(item, r * g.columns + c, g).key(c.to_string())),
        )
    });
    column()
        .s(|s| {
            s.padding(g.padding)
                .gap(g.gap)
                .radius(g.panel_radius)
                .bg(crate::theme::menu_background())
                .border_width(g.rim)
                .border_color(crate::theme::MENU_RIM)
        })
        .children(rows)
}

fn list_panel(spec: &Menu) -> El {
    let mut head = row().s(|s| s.align(Align::Center).gap(10).padding((8.0, 10.0)));
    if let Some(px) = &spec.image {
        head = head.child(image(px.clone(), 28, 28, Fit::Contain).s(|s| s.radius(0)));
    }
    let mut titles = column()
        .s(|s| s.flex(1).gap(1).min_w(0))
        .child(label(spec.title.clone(), 13, ui::TEXT).s(|s| s.weight(650).nowrap().ellipsis().clip()));
    if !spec.subtitle.is_empty() {
        titles = titles.child(label(spec.subtitle.clone(), 11, ui::MUTED));
    }
    let mut panel = column()
        .s(|s| {
            s.w(PANEL_WIDTH)
                .padding(6)
                .gap(2)
                .radius(14)
                .bg(crate::theme::menu_background())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
        })
        .child(head.child(titles));
    let sections = spec
        .sections
        .iter()
        .enumerate()
        .map(|(i, section)| (section, spec.section_titles.get(i).cloned().flatten()))
        .filter(|(section, _)| !section.is_empty());
    for (index, (section, title)) in sections.enumerate() {
        let mut col = column()
            .key(index.to_string())
            .s(|s| s.gap(0))
            .child(view().s(|s| s.h(1).margin((3.0, 8.0)).bg("rgba(var(--ink),0.07)")));
        if let Some(title) = title {
            col = col.child(label(title, 11, ui::MUTED).s(|s| s.weight(600).padding((4.0, 10.0, 2.0, 10.0))));
        }
        col = col.children(
            section
                .iter()
                .enumerate()
                .map(|(i, item)| menu_row(item).key(i.to_string())),
        );
        panel = panel.child(col);
    }
    panel
}

fn menu_view() -> El {
    let panel = match spec() {
        Some(spec) if spec.grid => Some(grid_panel(&spec)),
        Some(spec) => Some(list_panel(&spec)),
        None => None,
    };
    view()
        .s(|s| s.flex(1).align(Align::Start).justify(Justify::Start))
        .child(
            view()
                .id(PANEL_ID)
                .on_size(|w, h| {
                    // After the frame: placing the window resizes it, which paints again.
                    crate::rt::post(move || resize(w, h));
                })
                .s(|s| s.shrink(0))
                .child(panel),
        )
}

/// A new size while the menu is up (its content changed): placed again.
fn resize(width: f32, height: f32) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.size != (width, height);
        s.size = (width, height);
        changed && s.shown
    });
    if changed {
        place();
    }
}

fn place() {
    let Some((window, (w, h), scale, area, anchor_x, anchor)) = STATE.with(|s| {
        s.borrow().window.clone().map(|win| {
            (
                win,
                s.borrow().size,
                s.borrow().scale,
                s.borrow().area,
                s.borrow().anchor_x,
                s.borrow().anchor.clone(),
            )
        })
    }) else {
        return;
    };
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (8.0 * scale).round() as i32;
    let (x, y) = DockWindow::place_popup(anchor.as_deref(), width, height, gap, area, Some(anchor_x), 80.0);
    window.set_bounds(x, y, width, height);
    STATE.with(|s| s.borrow_mut().bounds = Area { x, y, width, height });
}

/// Creates the menu window once, hidden, so right-clicks open it without delay.
pub fn init_dock_menu() {
    if STATE.with(|s| s.borrow().window.is_some()) || CREATING.with(|c| c.replace(true)) {
        return;
    }
    let made = open(
        WindowOptions {
            title: MENU_TITLE.into(),
            width: PANEL_WIDTH as i32,
            height: 420,
            topmost: true,
            tool: true,
            visible: false,
            ..Default::default()
        },
        menu_view,
    );
    CREATING.with(|c| c.set(false));
    let window = match made {
        Ok(w) => w,
        Err(error) => {
            crate::log::write(format_args!("[menu] {error}"));
            return;
        }
    };
    window.on_key(|vk| {
        if vk == VK_ESCAPE {
            close_dock_menu();
        }
    });
    // Light dismiss: the menu is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if !active && STATE.with(|s| s.borrow().shown) && !holding() {
            close_dock_menu();
        }
    });
    // The dock takes no activation: a press on it closes the menu here. A press on the dock button
    // that opened it leaves it open: that click's toggle_dock_menu puts it away, as the taskbar's
    // flyouts do.
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !STATE.with(|s| s.borrow().shown) || holding() {
            return;
        }
        let anchor = STATE.with(|s| s.borrow().anchor.clone());
        if let Some(anchor) = anchor
            && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_dock_menu();
    }));
    STATE.with(|s| s.borrow_mut().window = Some(window));
}

/// Opens the dock's popup menu above the pointer.
pub fn show_dock_menu(menu: Menu) {
    show_dock_menu_with(menu, true);
}

/// `activate` false: opened under a drag, not activated (a window coming to the front ends the
/// drag's mouse capture); activate_dock_menu() hands it the focus after the drop.
pub fn show_dock_menu_with(menu: Menu, activate: bool) {
    init_dock_menu();
    let Some(window) = STATE.with(|s| s.borrow().window.clone()) else {
        return;
    };
    stop_hold();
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
        s.opening += 1;
        s.anchor = None;
        s.scale = scale;
        s.area = area;
        s.anchor_x = DockWindow::along(Some((cx, cy)), area);
    });
    MENU.with(|m| m.set(Some(Rc::new(menu))));
    // Laid out now, hidden, so it opens at its own size (the original waited for onSize).
    window.render_now();
    if let Some(r) = window.rect_of(PANEL_ID)
        && r.w > 0.0
        && r.h > 0.0
    {
        STATE.with(|s| s.borrow_mut().size = (r.w, r.h));
    }
    place();
    STATE.with(|s| s.borrow_mut().shown = true);
    window.show(true);
    window.render_now();
    // Development screenshots open it without taking the focus from the app in front.
    let capture = cfg!(debug_assertions) && std::env::var_os("WINDOWSBAR_RS_CAPTURE_MENU").is_some();
    if activate && !capture {
        remember_foreground();
        super::activate_popup(&window);
    } else if !activate {
        // Opened under a drag (an icon brought over the tray's arrow): the dragged icon's copy
        // stays above it.
        super::drag_ghost::raise_drag_ghost();
    }
}

/// Opens menu `menu.id` from dock button `anchor` (its node id), or closes it when it is open: a
/// second press of that button puts it away, as the taskbar's flyouts do.
pub fn toggle_dock_menu(menu: Menu, anchor: &str, activate: bool) {
    if menu.id.is_some() && spec().is_some_and(|s| s.id == menu.id) {
        close_dock_menu();
        return;
    }
    show_dock_menu_with(menu, activate);
    STATE.with(|s| s.borrow_mut().anchor = Some(anchor.to_string()));
}

/// Replaces the open menu's content when it is still menu `id` (its items changed while open, e.g.
/// a tray icon whose app quit); None closes it. Does nothing when another menu, or none, is open.
pub fn update_dock_menu(id: &str, menu: Option<Menu>) {
    if !spec().is_some_and(|s| s.id.as_deref() == Some(id)) {
        return;
    }
    match menu {
        None => close_dock_menu(),
        Some(mut m) => {
            m.id = Some(id.to_string());
            MENU.with(|s| s.set(Some(Rc::new(m))));
        }
    }
}

/// Gives an open menu the focus it did not take when opened under a drag, for its light dismiss.
pub fn activate_dock_menu(id: &str) {
    let open = STATE.with(|s| s.borrow().shown) && spec().is_some_and(|s| s.id.as_deref() == Some(id));
    if !open {
        return;
    }
    remember_foreground();
    if let Some(w) = STATE.with(|s| s.borrow().window.clone()) {
        super::activate_popup(&w);
    }
}

fn remember_foreground() {
    let own = STATE.with(|s| s.borrow().window.as_ref().map(Window::hwnd));
    let fg = foreground_window();
    // The app the user was in, or the dock when the click on it took the foreground (as the taskbar
    // keeps it when its flyout closes); never the menu itself.
    let previous = fg.filter(|&h| Some(h) != own && is_window_visible(h));
    STATE.with(|s| s.borrow_mut().previous = previous);
}

/// The menu window, for screenshots in development.
#[cfg(debug_assertions)]
pub fn window_hwnd() -> Option<HWND> {
    STATE.with(|s| s.borrow().window.as_ref().map(Window::hwnd))
}

pub fn menu_open() -> bool {
    spec().is_some()
}

/// The physical screen box of item `index` of open grid menu `id` (a hidden-icons flyout icon), for
/// popups that point at it; None when that menu is not up.
pub fn grid_cell_rect(id: &str, index: usize) -> Option<Area> {
    let spec = spec()?;
    let (shown, bounds, scale) = STATE.with(|s| (s.borrow().shown, s.borrow().bounds, s.borrow().scale));
    if !shown || !spec.grid || spec.id.as_deref() != Some(id) {
        return None;
    }
    let g = Grid::of(&spec);
    let step = g.cell + g.gap;
    let col = (index % g.columns) as f32;
    let row = (index / g.columns) as f32;
    let inset = g.rim + g.padding;
    Some(Area {
        x: (bounds.x as f32 + (inset + col * step) * scale).round() as i32,
        y: (bounds.y as f32 + (inset + row * step) * scale).round() as i32,
        width: (g.cell * scale).round() as i32,
        height: (g.cell * scale).round() as i32,
    })
}

/// The size (logical px) open grid menu `id` draws its icons at, for a dragged icon's copy that
/// starts over its cell; the default grid's when that menu is not up.
pub fn grid_icon_size(id: &str) -> f32 {
    spec()
        .filter(|s| s.grid && s.id.as_deref() == Some(id))
        .map_or(Grid::DEFAULT, |s| Grid::of(&s))
        .icon
}

/// A grid menu's panel, as the menu window draws it (node id `capture_panel_id()`), for offscreen
/// captures in development.
#[cfg(debug_assertions)]
pub fn capture_grid(spec: &Menu) -> El {
    view()
        .s(|s| s.flex(1).align(Align::Start).justify(Justify::Start).padding(16))
        .child(view().id(PANEL_ID).s(|s| s.shrink(0)).child(grid_panel(spec)))
}

#[cfg(debug_assertions)]
pub fn capture_panel_id() -> &'static str {
    PANEL_ID
}

/// Whether the point (physical screen px) is over open menu `id`.
pub fn point_on_dock_menu(id: &str, x: i32, y: i32) -> bool {
    let (shown, b) = STATE.with(|s| (s.borrow().shown, s.borrow().bounds));
    shown
        && spec().is_some_and(|s| s.id.as_deref() == Some(id))
        && x >= b.x
        && x < b.x + b.width
        && y >= b.y
        && y < b.y + b.height
}

pub fn close_dock_menu() {
    stop_hold();
    let (window, previous) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.opening += 1;
        s.anchor = None;
        s.shown = false;
        (s.window.clone(), s.previous.take())
    });
    if spec().is_none() {
        return;
    }
    MENU.with(|m| m.set(None));
    let Some(window) = window else { return };
    let focused = window.is_focused();
    window.show(false);
    // Closed while it has the keyboard (Esc, a choice): the window that had it before the menu
    // opened gets it back, as when a taskbar flyout closes. With none to go back to (it closed, or
    // was a hidden window), the desktop takes it, as when the last window goes.
    if !focused {
        return;
    }
    match previous {
        Some(h) if is_window_visible(h) => activate_window(h),
        _ => activate_desktop(),
    }
}
