//! The folder stack's flyout (widgets::builtin::stacks): the folder's newest items in a grid over
//! its tile, as the macOS Dock's grid stack. The panel grows out of the tile (a fade, and a scale
//! from the tile's side of it), then its cells come in one diagonal after another, each fading in
//! and rising from the dock's side; with Windows' Animation effects off only the fades run. A
//! click opens an item (a folder in Explorer), a right-click offers "Otwórz" and "Pokaż w
//! folderze". The grid holds the newest twenty; "Pokaż wszystkie (N)" opens the folder for the
//! rest. The window takes the keyboard (Esc closes it) and closes on a click elsewhere, when
//! another app comes to the front, or on the tile.
//!
//! The animation runs inside the window: the native window is placed once and never moved or
//! resized while it plays.

use std::cell::{Cell, RefCell};

use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::fluent_glyph;
use super::hover_tip::hide_tip;
use crate::native::desktop::show_in_folder;
use crate::native::dock_window::{Area, DockWindow};
use crate::native::win32::{cursor_pos, monitor_at};
use crate::rt;
use crate::services::icons::icon_for;
use crate::services::taskbar_prefs::Edge;
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::controls::shadow;
use crate::ui::store::Store;
use crate::ui::text::{TextStyle, advance};
use crate::ui::window::{Window, WindowOptions, on_any_press, open};
use crate::ui::{
    Align, Cursor, Easing, El, Fit, Justify, MotionValues, Prop, Sides, StateStyle, TextAlign, Transform, column,
    image, label, pressable, row, view,
};
use crate::widgets::builtin::stacks::{self, Entry};

const TITLE: &str = "WindowsBar Stos";
const COLS: usize = 5;
const ROWS: usize = 4;
/// The grid shows this many, newest first; "Pokaż wszystkie (N)" opens the rest in Explorer.
const SHOWN: usize = COLS * ROWS;
const CELL_W: f32 = 84.0;
const CELL_H: f32 = 100.0;
const ICON: f32 = 48.0;
const CELL_GAP: f32 = 4.0;
const PAD: f32 = 12.0;
const GRID_W: f32 = COLS as f32 * CELL_W + (COLS - 1) as f32 * CELL_GAP;
/// The grid, its padding and the panel's 1 px rim.
const WIDTH: f32 = GRID_W + 2.0 * PAD + 2.0;
const HEADER_H: f32 = 56.0;
const FOOTER_H: f32 = 40.0;
const EMPTY_H: f32 = 160.0;
/// Between the dock and the panel.
const GAP: f32 = 12.0;
const NAME_SIZE: f32 = 11.5;
const NAME_LINE: f32 = 1.3;
/// A name's lines: the cell less a little air on both sides.
const NAME_W: f32 = CELL_W - 8.0;
const PANEL_ID: &str = "stack-panel";
const MENU_W: f32 = 200.0;
/// The panel grows from this scale, about the tile's side of it.
const FROM_SCALE: f32 = 0.88;
const GROW_MS: f32 = 220.0;
const FADE_MS: f32 = 150.0;
/// The cells' wave: they start this long after the panel, one diagonal after another
/// STAGGER_STEP apart, the last no later than STAGGER_MAX after the first.
const STAGGER_START: f32 = 40.0;
const STAGGER_STEP: f32 = 18.0;
const STAGGER_MAX: f32 = 150.0;
/// How far a cell rises into place.
const RISE: f32 = 7.0;

// Segoe Fluent Icons.
const G_FOLDER: u32 = 0xe8b7;
const G_OPEN: u32 = 0xe8a7;
const G_SHOW: u32 = 0xec50;
const G_RIGHT: u32 = 0xe76c;

/// A cell's small menu (right-click), at a point of the panel.
#[derive(Clone, Debug, PartialEq)]
struct CellMenu {
    path: String,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Ui {
    /// The stack widget whose folder this is.
    instance: String,
    folder: String,
    /// Items newer than this (ms since 1970) arrived since the last look: they keep their dot.
    new_since: u64,
    /// Counts the openings: the panel is a new element each time, so it enters again.
    opened: u32,
    /// The translate that goes with the panel's starting scale, so it grows from the tile.
    grow_from: (f32, f32),
    /// Where the cells rise from (towards the dock).
    rise: (f32, f32),
    menu: Option<CellMenu>,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    shown: bool,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    /// The tile's node in the dock.
    anchor: String,
    last_bounds: (i32, i32, i32, i32),
}

thread_local! {
    static UI: Store<Ui> = Store::new(Ui::default());
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
    /// The stack the flyout is open for ("" when closed), for its tile's highlight.
    static OPEN: Store<String> = Store::new(String::new());
    /// Development captures: the panel without a window.
    static CAPTURE: Cell<bool> = const { Cell::new(false) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn ui() -> Ui {
    UI.with(|u| u.get().clone())
}

fn set_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|u| u.update_if_changed(f));
}

// ---------------------------------------------------------------- the animation's geometry

/// Where the panel grows from (panel px): the middle of its side towards the dock, moved along
/// that side to the tile (`tile`, panel px) when the panel could not be centred on it.
fn origin(edge: Edge, size: (f32, f32), tile: Option<(f32, f32)>) -> (f32, f32) {
    let (w, h) = size;
    let (tx, ty) = tile.unwrap_or((w / 2.0, h / 2.0));
    match edge {
        Edge::Bottom => (tx.clamp(0.0, w), h),
        Edge::Top => (tx.clamp(0.0, w), 0.0),
        Edge::Left => (0.0, ty.clamp(0.0, h)),
        Edge::Right => (w, ty.clamp(0.0, h)),
    }
}

/// The translate that, with the panel at `scale` about its centre (the engine's transforms are),
/// keeps the point `at` (panel px) where it is.
fn hold_point(size: (f32, f32), at: (f32, f32), scale: f32) -> (f32, f32) {
    let k = 1.0 - scale;
    ((at.0 - size.0 / 2.0) * k, (at.1 - size.1 / 2.0) * k)
}

/// Where the cells rise from: a few px towards the dock.
fn rise_from(edge: Edge) -> (f32, f32) {
    match edge {
        Edge::Bottom => (0.0, RISE),
        Edge::Top => (0.0, -RISE),
        Edge::Left => (-RISE, 0.0),
        Edge::Right => (RISE, 0.0),
    }
}

/// When cell `index` starts to come in (ms after the panel): one diagonal of the grid after
/// another, the whole wave within STAGGER_MAX.
fn cell_delay(index: usize) -> f32 {
    let diagonal = (index / COLS + index % COLS) as f32;
    STAGGER_START + (diagonal * STAGGER_STEP).min(STAGGER_MAX)
}

/// The panel's size for `shown` cells (and the "Pokaż wszystkie" row when `more`), before it is
/// laid out: to know where it grows from when it first shows.
fn panel_size(shown: usize, more: bool) -> (f32, f32) {
    let body = if shown == 0 {
        EMPTY_H
    } else {
        let rows = shown.div_ceil(COLS) as f32;
        rows * CELL_H + (rows - 1.0) * CELL_GAP + 2.0 * PAD
    };
    (WIDTH, HEADER_H + body + if more { FOOTER_H } else { 0.0 } + 2.0)
}

// ---------------------------------------------------------------- names on two lines

/// A name on up to two lines, as Explorer wraps names: as much as fits the first (`fits`), broken
/// after a space, dash, underscore or dot unless that leaves the line less than a third full, and
/// the rest (which ends in an ellipsis where it is still too long).
fn split_name(name: &str, fits: impl Fn(&str) -> bool) -> (String, Option<String>) {
    if fits(name) {
        return (name.to_string(), None);
    }
    let ends: Vec<usize> = name.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
    if ends.len() < 2 {
        return (name.to_string(), None);
    }
    // How many characters fit: at least one, never all.
    let (mut lo, mut hi) = (1usize, ends.len());
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if fits(&name[..ends[mid - 1]]) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let cut = ends[lo - 1];
    // The last break, by characters (lo of them fit).
    let at = name[..cut]
        .char_indices()
        .enumerate()
        .filter(|(_, (_, c))| matches!(c, ' ' | '-' | '_' | '.' | ',' | ')'))
        .map(|(n, (i, c))| (n + 1, i + c.len_utf8()))
        .filter(|&(chars, _)| chars * 3 >= lo)
        .last()
        .map_or(cut, |(_, at)| at);
    let (first, rest) = name.split_at(at);
    let rest = rest.trim_start();
    if rest.is_empty() {
        return (first.to_string(), None);
    }
    (first.trim_end().to_string(), Some(rest.to_string()))
}

fn two_lines(name: &str) -> (String, Option<String>) {
    let style = TextStyle {
        size: NAME_SIZE,
        line_height: NAME_LINE,
        ..TextStyle::default()
    };
    // A little slack: the label's own layout rounds differently.
    split_name(name, |s| advance(s, &style) <= NAME_W - 2.0)
}

// ---------------------------------------------------------------- actions

fn open_item(path: &str) {
    close_stack_flyout();
    launch(path);
}

fn reveal(path: &str) {
    close_stack_flyout();
    show_in_folder(path);
}

fn open_folder() {
    let folder = ui().folder;
    close_stack_flyout();
    launch(&folder);
}

fn open_menu(path: &str, x: f32, y: f32) {
    let path = path.to_string();
    set_ui(|u| u.menu = Some(CellMenu { path, x, y }));
}

fn close_menu() {
    set_ui(|u| u.menu = None);
}

// ---------------------------------------------------------------- the panel

fn nowrap(text: impl Into<String>, size: f32, color: &str) -> El {
    label(text, size, color).s(|s| s.nowrap().ellipsis().clip())
}

fn header(u: &Ui, total: usize) -> El {
    let icon = match icon_for(&u.folder, 28.0) {
        Some(px) => image(px, 28.0, 28.0, Fit::Contain).s(|s| s.radius(0)),
        None => fluent_glyph(G_FOLDER, 24.0, ui::MUTED),
    };
    let count = if total == 0 {
        "Pusty folder".to_string()
    } else {
        stacks::count_pl(total)
    };
    let explorer = pressable()
        .on_click(open_folder)
        .s(|s| {
            s.row()
                .shrink(0)
                .align(Align::Center)
                .gap(8)
                .h(30)
                .padding(Sides::x(11.0))
                .radius(6)
                .cursor(Cursor::Pointer)
                .bg("rgba(var(--ink),0.06)")
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.11)"))
                .active(StateStyle::new().bg("rgba(var(--ink),0.15)"))
        })
        .child(fluent_glyph(G_FOLDER, 13.0, ui::TEXT))
        .child(nowrap("Otwórz w Eksploratorze", 12.0, ui::TEXT));
    row()
        .s(|s| {
            s.h(HEADER_H)
                .shrink(0)
                .padding(Sides::x(14.0))
                .gap(10)
                .align(Align::Center)
                .border_width(Sides::all(0.0).bottom(1.0))
                .border_color("rgba(var(--ink),0.07)")
        })
        .child(icon)
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(1))
                .child(nowrap(stacks::folder_name(&u.folder), 14.0, ui::TEXT).s(|s| s.weight(600)))
                .child(nowrap(count, 11.5, ui::MUTED)),
        )
        .child(explorer)
}

fn name_line(text: String) -> El {
    label(text, NAME_SIZE, ui::TEXT).s(|s| {
        s.w(NAME_W)
            .nowrap()
            .ellipsis()
            .clip()
            .text_align(TextAlign::Center)
            .line_height(NAME_LINE)
    })
}

/// An item: its icon (with a dot when it is new) and its name on up to two lines. It comes in
/// after `cell_delay(index)`, fading in and rising from the dock's side.
fn cell(u: &Ui, e: &Entry, index: usize) -> El {
    let icon = match icon_for(&e.path, ICON) {
        Some(px) => image(px, ICON, ICON, Fit::Contain).s(|s| s.radius(0)),
        None => view().s(|s| s.w(ICON).h(ICON).radius(8).bg("rgba(var(--ink),0.1)")),
    };
    let dot = (e.time > u.new_since).then(|| {
        view().s(|s| {
            s.absolute()
                .top(-2)
                .right(-2)
                .w(10)
                .h(10)
                .radius(5)
                .bg(ui::BLUE)
                .border_width(1)
                .border_color("rgba(0,0,0,0.45)")
        })
    });
    let (first, second) = two_lines(&e.name);
    let (opened, shown) = (e.path.clone(), e.path.clone());
    let body = pressable()
        .on_click(move || open_item(&opened))
        .on_context_menu(move |p| open_menu(&shown, p.x, p.y))
        .s(|s| {
            s.column()
                .w(CELL_W)
                .h(CELL_H)
                .padding(Sides::all(0.0).top(9.0))
                .gap(6)
                .align(Align::Center)
                .radius(8)
                .cursor(Cursor::Pointer)
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                .active(StateStyle::new().bg("rgba(var(--ink),0.13)"))
        })
        .child(view().s(|s| s.relative()).child(icon).child(dot))
        .child(
            column()
                .s(|s| s.align(Align::Center))
                .child(name_line(first))
                .child(second.map(name_line)),
        );
    let delay = cell_delay(index);
    // The wave is on a wrapper: the cell's own hover and press stay quick.
    view()
        .key(e.path.clone())
        .s(move |s| {
            s.transition_with(Prop::Opacity, 180.0, delay, Easing::EaseOut)
                .transition_with(Prop::Transform, 260.0, delay, Easing::EaseOut)
        })
        .motion_from(
            MotionValues::new()
                .opacity(0)
                .transform(Transform::translate(u.rise.0, u.rise.1)),
        )
        .child(body)
}

fn grid(u: &Ui, shown: &[Entry]) -> El {
    // One wrapping row keyed by path: a new item moves the others without making them new.
    let cells = row()
        .s(|s| s.w(GRID_W).wrap(true).gap(CELL_GAP))
        .children(shown.iter().enumerate().map(|(i, e)| cell(u, e, i)));
    view().s(|s| s.padding(PAD).shrink(0).align(Align::Center)).child(cells)
}

fn empty(u: &Ui) -> El {
    column()
        .s(|s| {
            s.h(EMPTY_H)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .gap(12)
                .padding(Sides::x(24.0))
                .transition_with(Prop::Opacity, 180.0, STAGGER_START, Easing::EaseOut)
                .transition_with(Prop::Transform, 260.0, STAGGER_START, Easing::EaseOut)
        })
        .motion_from(
            MotionValues::new()
                .opacity(0)
                .transform(Transform::translate(u.rise.0, u.rise.1)),
        )
        .child(fluent_glyph(G_FOLDER, 34.0, ui::FAINT))
        .child(
            label("Folder jest pusty. Przeciągnij tu pliki.", 13.0, ui::MUTED).s(|s| s.text_align(TextAlign::Center)),
        )
}

fn footer(total: usize) -> El {
    pressable()
        .on_click(open_folder)
        .s(|s| {
            s.row()
                .h(FOOTER_H)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .gap(6)
                .cursor(Cursor::Pointer)
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.07)")
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.05)"))
                .transition_with(Prop::Opacity, 180.0, STAGGER_START + STAGGER_MAX, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0))
        .child(label(format!("Pokaż wszystkie ({total})"), 12.5, ui::BLUE).s(|s| s.weight(600)))
        .child(fluent_glyph(G_RIGHT, 10.0, ui::BLUE))
}

fn menu_item(glyph: u32, text: &str, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(12)
                .h(32)
                .padding(Sides::x(10.0))
                .radius(6)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
        })
        .child(fluent_glyph(glyph, 13.0, ui::TEXT))
        .child(nowrap(text.to_string(), 12.5, ui::TEXT))
}

/// A cell's small menu over the panel, and the catcher behind it that closes it.
fn overlay(u: &Ui) -> Option<El> {
    let m = u.menu.as_ref()?;
    let (w, h) = with(|s| s.size);
    let height = 2.0 * 33.0 + 10.0;
    let x = m.x.min(w - MENU_W - 8.0).max(8.0);
    let y = (if m.y + height > h - 8.0 { m.y - height } else { m.y }).max(8.0);
    let (opened, shown) = (m.path.clone(), m.path.clone());
    let menu = column()
        .on_click(|| {})
        .s(|s| {
            s.w(MENU_W)
                .padding(5)
                .gap(1)
                .radius(8)
                .bg(crate::theme::menu_solid_background().as_str())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
                .shadow(shadow(0.0, 8.0, 24.0, "rgba(0,0,0,0.35)"))
                .transition(Prop::Opacity, 110.0, Easing::EaseOut)
                .transition(Prop::Transform, 150.0, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0).transform(Transform::scale(0.97)))
        .child(menu_item(G_OPEN, "Otwórz", move || open_item(&opened)))
        .child(menu_item(G_SHOW, "Pokaż w folderze", move || reveal(&shown)));
    Some(
        pressable()
            .on_click(close_menu)
            .on_context_menu(|_| close_menu())
            .s(|s| s.absolute().inset(0).z(5))
            .child(view().s(move |s| s.absolute().left(x).top(y)).child(menu)),
    )
}

fn panel() -> El {
    let u = ui();
    if u.folder.is_empty() {
        return view().id(PANEL_ID).s(|s| s.w(WIDTH).h(1));
    }
    let entries = stacks::listing(&u.folder);
    let total = entries.len();
    let shown: Vec<Entry> = entries.into_iter().take(SHOWN).collect();
    let body = if shown.is_empty() { empty(&u) } else { grid(&u, &shown) };
    column()
        .id(PANEL_ID)
        .key(format!("stack-panel-{}", u.opened))
        .on_size(|w, h| rt::post(move || resized(w, h)))
        .s(|s| {
            s.align_self(Align::Start)
                .relative()
                .shrink(0)
                .w(WIDTH)
                .radius(12)
                .clip()
                .bg(crate::theme::menu_background())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
                .transition(Prop::Opacity, FADE_MS, Easing::EaseOut)
                .transition(Prop::Transform, GROW_MS, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0).transform(Transform {
            x: u.grow_from.0,
            y: u.grow_from.1,
            scale_x: FROM_SCALE,
            scale_y: FROM_SCALE,
        }))
        .child(header(&u, total))
        .child(body)
        .child((total > SHOWN).then(|| footer(total)))
        .child(overlay(&u))
}

fn flyout_view() -> El {
    view().child(panel())
}

/// The panel alone for the stack widget `instance` showing `folder` (its listing as read or as
/// set for the capture), for offscreen captures; `menu`: a cell's menu open on that item.
#[cfg(debug_assertions)]
pub fn capture_view(instance: &str, folder: &str, new_since: u64, menu: Option<&str>) -> El {
    CAPTURE.with(|c| c.set(true));
    let total = stacks::listing(folder).len();
    let size = panel_size(total.min(SHOWN), total > SHOWN);
    with(|s| s.size = size);
    set_ui(|u| {
        *u = Ui {
            instance: instance.to_string(),
            folder: folder.to_string(),
            new_since,
            opened: 1,
            grow_from: hold_point(size, origin(Edge::Bottom, size, None), FROM_SCALE),
            rise: rise_from(Edge::Bottom),
            menu: menu.map(|path| CellMenu {
                path: path.to_string(),
                x: 150.0,
                y: 120.0,
            }),
        }
    });
    view().s(|s| s.padding(8)).child(panel())
}

/// The size of `capture_view` over `folder`'s listing (logical px).
#[cfg(debug_assertions)]
pub fn capture_size(folder: &str) -> (f32, f32) {
    let total = stacks::listing(folder).len();
    let (w, h) = panel_size(total.min(SHOWN), total > SHOWN);
    (w + 16.0, h + 16.0)
}

// ---------------------------------------------------------------- the window

fn resized(w: f32, h: f32) {
    let shown = with(|s| {
        s.size = (w, h);
        s.shown
    });
    if shown && !CAPTURE.with(Cell::get) {
        place();
    }
}

/// Where the panel goes for `size` (logical px): above the dock (never over it), centred on the
/// tile, kept on screen. Physical px: x, y, width, height.
fn bounds(size: (f32, f32)) -> Option<(i32, i32, i32, i32)> {
    let (scale, area, cursor_x, anchor) = with(|s| (s.scale, s.area, s.cursor_x, s.anchor.clone()));
    let area = area?;
    if size.0 <= 0.0 {
        return None;
    }
    let width = (size.0 * scale).ceil() as i32;
    let height = (size.1 * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    let center = DockWindow::node_center(&anchor).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(Some(&anchor), width, height, gap, area, Some(center), 56.0);
    Some((x, y, width, height))
}

fn place() {
    let (win, size) = with(|s| (s.window.clone(), s.size));
    let (Some(win), Some(b)) = (win, bounds(size)) else {
        return;
    };
    let changed = with(|s| {
        let changed = s.last_bounds != b;
        s.last_bounds = b;
        changed
    });
    if changed {
        win.set_bounds(b.0, b.1, b.2, b.3);
    }
}

fn on_anchor() -> bool {
    let anchor = with(|s| s.anchor.clone());
    !anchor.is_empty() && DockWindow::pointer_on(&anchor)
}

fn window() -> Option<Window> {
    if let Some(w) = with(|s| s.window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: WIDTH as i32 + 40,
            height: 600,
            topmost: true,
            tool: true,
            visible: false,
            ..Default::default()
        },
        flyout_view,
    );
    let window = match made {
        Ok(w) => w,
        Err(error) => {
            crate::log::write(format_args!("[stack-flyout] {error}"));
            return None;
        }
    };
    window.on_key(|vk| {
        if vk == VK_ESCAPE.0 as u32 {
            if ui().menu.is_some() {
                close_menu();
            } else {
                close_stack_flyout();
            }
        }
    });
    // Light dismiss: the panel is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if active || !stack_flyout_open() || on_anchor() {
            return;
        }
        close_stack_flyout();
    });
    // The dock takes no activation: a press on it closes the panel, except on the tile itself
    // (that click's toggle puts it away).
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !stack_flyout_open() {
            return;
        }
        let anchor = with(|s| s.anchor.clone());
        if !anchor.is_empty() && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_stack_flyout();
    }));
    with(|s| s.window = Some(window.clone()));
    // A first frame now, while it is hidden and empty: the window makes its graphics on its first
    // frame, which takes a while, and the first opening's animation would be spent on it.
    window.render_now();
    Some(window)
}

/// Opens the grid of stack `instance`'s `folder` above its tile `anchor` (the tile's node id);
/// items newer than `new_since` (ms) keep a dot this time.
pub fn open_stack_flyout(instance: &str, folder: &str, anchor: &str, new_since: u64) {
    let Some(win) = window() else { return };
    hide_tip();
    let tile = DockWindow::node_screen_rect(anchor);
    let (cx, cy) = tile
        .map(|r| (r.x + r.width / 2, r.y + r.height / 2))
        .unwrap_or_else(cursor_pos);
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    with(|s| {
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
        s.anchor = anchor.to_string();
    });
    // Where it will show, worked out before its first frame: the panel grows from the tile's
    // side of it, and its first frame starts the growth.
    let total = stacks::listing(folder).len();
    let size = panel_size(total.min(SHOWN), total > SHOWN);
    let edge = DockWindow::bar_of_node(anchor)
        .or_else(DockWindow::current)
        .map_or(Edge::Bottom, |d| d.edge());
    let tile_at = bounds(size).map(|(x, y, _, _)| ((cx - x) as f32 / scale, (cy - y) as f32 / scale));
    let grow_from = hold_point(size, origin(edge, size, tile_at), FROM_SCALE);
    set_ui(|u| {
        *u = Ui {
            instance: instance.to_string(),
            folder: folder.to_string(),
            new_since,
            opened: u.opened.wrapping_add(1),
            grow_from,
            rise: rise_from(edge),
            menu: None,
        }
    });
    // Laid out now, before placing, so it never flashes at the old size.
    win.render_now();
    if let Some(r) = win.rect_of(PANEL_ID) {
        with(|s| s.size = (r.w, r.h));
    }
    with(|s| {
        s.shown = true;
        s.last_bounds = (0, 0, 0, 0);
    });
    place();
    win.show(true);
    win.render_now();
    super::activate_popup(&win);
    OPEN.with(|o| o.set(instance.to_string()));
}

/// Closes the flyout at once, as the dock's other flyouts close.
pub fn close_stack_flyout() {
    let (win, shown) = with(|s| {
        let shown = std::mem::take(&mut s.shown);
        s.last_bounds = (0, 0, 0, 0);
        s.anchor.clear();
        (s.window.clone(), shown)
    });
    if shown && let Some(w) = win {
        w.show(false);
    }
    set_ui(|u| u.menu = None);
    OPEN.with(|o| o.update_if_changed(|o| o.clear()));
}

pub fn stack_flyout_open() -> bool {
    with(|s| s.shown)
}

/// Whether the flyout is open for stack `instance` (its tile shows it).
pub fn open_for(instance: &str) -> bool {
    OPEN.with(|o| *o.get() == instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_from_the_tiles_side() {
        let size = (460.0, 300.0);
        // A bottom dock, the panel centred on the tile: from the middle of its bottom edge.
        let at = origin(Edge::Bottom, size, Some((230.0, 400.0)));
        assert_eq!(at, (230.0, 300.0));
        let (x, y) = hold_point(size, at, 0.88);
        assert!(x.abs() < 1e-4);
        assert!((y - 150.0 * 0.12).abs() < 1e-4);
        // That point stays put: scaled about the centre, then moved.
        let moved = |p: (f32, f32)| ((p.0 - 230.0) * 0.88 + 230.0 + x, (p.1 - 150.0) * 0.88 + 150.0 + y);
        let still = moved(at);
        assert!((still.0 - at.0).abs() < 1e-3 && (still.1 - at.1).abs() < 1e-3);
        // Kept on screen beside a tile at the edge: from the tile, on the panel's side.
        assert_eq!(origin(Edge::Bottom, size, Some((-40.0, 0.0))), (0.0, 300.0));
        assert_eq!(origin(Edge::Left, size, Some((-20.0, 80.0))), (0.0, 80.0));
        assert_eq!(origin(Edge::Top, size, None), (230.0, 0.0));
        assert_eq!(origin(Edge::Right, size, None), (460.0, 150.0));
    }

    #[test]
    fn cells_come_in_by_diagonals_within_the_cap() {
        assert_eq!(cell_delay(0), STAGGER_START);
        assert_eq!(cell_delay(1), cell_delay(COLS));
        assert_eq!(cell_delay(1) - cell_delay(0), STAGGER_STEP);
        let last = cell_delay(SHOWN - 1) - cell_delay(0);
        assert!(last <= STAGGER_MAX, "the wave takes {last} ms");
    }

    #[test]
    fn the_panel_is_sized_ahead() {
        assert_eq!(panel_size(0, false).1, HEADER_H + EMPTY_H + 2.0);
        assert_eq!(panel_size(5, false).1, HEADER_H + CELL_H + 2.0 * PAD + 2.0);
        assert_eq!(
            panel_size(SHOWN, true).1,
            HEADER_H + 4.0 * CELL_H + 3.0 * CELL_GAP + 2.0 * PAD + FOOTER_H + 2.0
        );
    }

    #[test]
    fn names_break_on_two_lines() {
        // Ten characters fit a line.
        let fits = |s: &str| s.chars().count() <= 10;
        assert_eq!(split_name("raport.pdf", fits), ("raport.pdf".into(), None));
        assert_eq!(
            split_name("Faktura 2026-11.pdf", fits),
            ("Faktura".into(), Some("2026-11.pdf".into()))
        );
        // No break in the line's second half: cut where it is full.
        assert_eq!(
            split_name("Zdjęcieztelefonu.jpg", fits),
            ("Zdjęciezte".into(), Some("lefonu.jpg".into()))
        );
        assert_eq!(
            split_name("setup_x64_v2.exe", fits),
            ("setup_x64_".into(), Some("v2.exe".into()))
        );
        // A word that would end the line early still breaks there, counted in characters.
        assert_eq!(
            split_name("zakup ółówek.pdf", fits),
            ("zakup".into(), Some("ółówek.pdf".into()))
        );
        // One too early (under a third of the line) does not.
        assert_eq!(
            split_name("a bcdefghijklmnop", fits),
            ("a bcdefghi".into(), Some("jklmnop".into()))
        );
    }
}
