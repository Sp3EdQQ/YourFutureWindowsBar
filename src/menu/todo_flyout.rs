//! The to-do panel over a to-do tile: today's routines and the tasks, ticked off with a click on
//! the row, added from the field at the top (Enter adds and keeps the field for the next one),
//! edited in place and removed with the row's buttons, reordered from its right-click menu. The
//! second page holds the routines: their weekdays, streaks and the last week. The window takes
//! the keyboard (typing goes to the field) and closes on Esc, on a click elsewhere or on the tile.

use std::cell::{Cell, RefCell};
use std::f32::consts::PI;
use std::rc::Rc;

use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
#[cfg(debug_assertions)]
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

use super::fluent_glyph;
use super::hover_tip::hide_tip;
use crate::native::dock_window::{Area, DockWindow};
use crate::native::win32::{cursor_pos, monitor_at, take_foreground};
use crate::rt;
use crate::services::clock::now_ms;
use crate::services::todos::{self as todo, DAILY, DAY_LETTERS, Day, Item, Mark, Routine, Task, WEEKEND, WORKDAYS};
use crate::theme::ui;
use crate::ui::controls::{InputOptions, input_with, set_input_value, shadow};
use crate::ui::store::Store;
use crate::ui::svg::{LineCap, Svg, circle, path};
use crate::ui::window::{Window, WindowOptions, focus_id, on_any_press, open};
use crate::ui::{
    Align, Cursor, Easing, El, Justify, Length, MotionValues, Prop, Sides, StateStyle, Style, TextAlign, Transform,
    column, label, pressable, row, scroll, svg, view,
};
use crate::widgets::Ctx;

const TITLE: &str = "WindowsBar Zadania";
const WIDTH: f32 = 380.0;
/// Between the dock and the panel.
const GAP: f32 = 12.0;
const PAD: f32 = 16.0;
/// The list scrolls past this height (less on a short screen).
const MAX_LIST: f32 = 430.0;
const PANEL_ID: &str = "todo-panel";
const ADD_ID: &str = "todo-add";
const EDIT_ID: &str = "todo-edit";
const MENU_W: f32 = 220.0;
/// A streak's flame.
const FLAME: &str = ui::ORANGE;

// Segoe Fluent Icons.
const G_ADD: u32 = 0xe710;
const G_CHECK: u32 = 0xe73e;
const G_EDIT: u32 = 0xe70f;
const G_DELETE: u32 = 0xe74d;
const G_CANCEL: u32 = 0xe711;
const G_UP: u32 = 0xe74a;
const G_DOWN: u32 = 0xe74b;
const G_REPEAT: u32 = 0xe8ee;
const G_SETTINGS: u32 = 0xe713;
const G_RIGHT: u32 = 0xe76c;
const G_OPEN: u32 = 0xe70d;
const G_CLEAR: u32 = 0xe894;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Page {
    #[default]
    Today,
    Routines,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Task,
    Routine,
}

/// A row's small menu (right-click), at a point of the panel.
#[derive(Clone, Debug, PartialEq)]
struct RowMenu {
    kind: Kind,
    index: usize,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct Ui {
    page: Page,
    /// What the field at the top holds.
    draft: String,
    /// The schedule a routine added from the field gets.
    new_days: u8,
    editing: Option<(Kind, usize)>,
    edit_text: String,
    menu: Option<RowMenu>,
    hide_done: bool,
    max_list: f32,
    /// Counts the openings: the panel is a new element each time, so it enters again.
    opened: u32,
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            page: Page::Today,
            draft: String::new(),
            new_days: DAILY,
            editing: None,
            edit_text: String::new(),
            menu: None,
            hide_done: false,
            max_list: MAX_LIST,
            opened: 0,
        }
    }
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
    /// The to-do widget whose list this is.
    instance: String,
    last_bounds: (i32, i32, i32, i32),
}

thread_local! {
    static UI: Store<Ui> = Store::new(Ui::default());
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
    /// The widget the panel is open for ("" when closed), for its tile's highlight.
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

/// The widget's context (its config holds the list).
fn ctx() -> Option<Ctx> {
    let id = with(|s| s.instance.clone());
    crate::widgets::host::mounted(&id).map(|m| m.ctx.clone())
}

fn title(c: &Ctx) -> String {
    let t = c.get_str("title");
    if t.trim().is_empty() { "Zadania".into() } else { t }
}

fn nowrap(text: impl Into<String>, size: f32, color: &str) -> El {
    label(text, size, color).s(|s| s.nowrap().ellipsis().clip())
}

// ---------------------------------------------------------------- actions

fn toggle(item: Item) {
    let Some(c) = ctx() else { return };
    match item {
        Item::Task(i) => todo::toggle_task(&c, i),
        Item::Routine(i) => todo::toggle_routine(&c, i, todo::today()),
    }
    set_ui(|u| u.menu = None);
}

fn submit_draft(value: String) {
    let Some(c) = ctx() else { return };
    let u = ui();
    let added = match u.page {
        Page::Today => todo::add_task(&c, &value),
        Page::Routines => todo::add_routine(&c, &value, u.new_days),
    };
    if added {
        set_input_value(ADD_ID, "");
        set_ui(|u| u.draft.clear());
    }
}

fn show_page(page: Page) {
    set_ui(|u| {
        u.page = page;
        u.menu = None;
        u.editing = None;
    });
}

fn text_of(c: &Ctx, kind: Kind, i: usize) -> Option<String> {
    match kind {
        Kind::Task => todo::tasks(c).get(i).map(|t| t.text.clone()),
        Kind::Routine => todo::routines(c).get(i).map(|r| r.text.clone()),
    }
}

fn start_edit(kind: Kind, i: usize) {
    let Some(text) = ctx().and_then(|c| text_of(&c, kind, i)) else {
        return;
    };
    set_input_value(EDIT_ID, &text);
    set_ui(|u| {
        u.editing = Some((kind, i));
        u.edit_text = text;
        u.menu = None;
    });
    if let Some(w) = with(|s| s.window.clone()) {
        w.render_now();
        focus_id(&w, EDIT_ID);
    }
}

fn commit_edit(value: String) {
    let (Some(c), Some((kind, i))) = (ctx(), ui().editing) else {
        return;
    };
    match kind {
        Kind::Task => todo::rename_task(&c, i, &value),
        Kind::Routine => todo::rename_routine(&c, i, &value),
    }
    set_ui(|u| u.editing = None);
    if let Some(w) = with(|s| s.window.clone()) {
        focus_id(&w, ADD_ID);
    }
}

fn cancel_edit() {
    set_ui(|u| u.editing = None);
}

fn remove(kind: Kind, i: usize) {
    let Some(c) = ctx() else { return };
    match kind {
        Kind::Task => todo::remove_task(&c, i),
        Kind::Routine => todo::remove_routine(&c, i),
    }
    set_ui(|u| {
        u.menu = None;
        u.editing = None;
    });
}

fn shift(kind: Kind, i: usize, delta: i32) {
    let Some(c) = ctx() else { return };
    match kind {
        Kind::Task => todo::move_task(&c, i, delta),
        Kind::Routine => todo::move_routine(&c, i, delta),
    }
    set_ui(|u| u.menu = None);
}

fn open_menu(kind: Kind, index: usize, x: f32, y: f32) {
    set_ui(|u| {
        u.menu = Some(RowMenu { kind, index, x, y });
        u.editing = None;
    });
}

fn close_menu() {
    set_ui(|u| u.menu = None);
}

fn open_settings() {
    let id = with(|s| s.instance.clone());
    close_todo_flyout();
    crate::dock::open_widget_settings(&id);
}

// ---------------------------------------------------------------- pieces

/// A ring with the day's share: the track, and an arc from 12 o'clock.
fn ring(value: f64, size: f32, color: &str) -> El {
    let w = 3.5f32;
    let r = (size - w) / 2.0;
    let c = size / 2.0;
    let mut shape =
        Svg::with_box([0.0, 0.0, size, size]).shape(circle(c, c, r).fill("none").stroke(ui::TRACK).stroke_width(w));
    let v = value.clamp(0.0, 1.0) as f32;
    if v >= 0.999 {
        shape = shape.shape(circle(c, c, r).fill("none").stroke(color).stroke_width(w));
    } else if v > 0.001 {
        let a = -PI / 2.0 + v * PI * 2.0;
        let (x, y) = (c + r * a.cos(), c + r * a.sin());
        let large = u8::from(v > 0.5);
        shape = shape.shape(
            path(&format!("M {c} {} A {r} {r} 0 {large} 1 {x:.2} {y:.2}", c - r))
                .fill("none")
                .stroke(color)
                .stroke_width(w)
                .cap(LineCap::Round),
        );
    }
    svg(shape, size, size)
}

/// The round box of a row: empty, a faint tick on hover, filled green with a tick once done.
fn check_box(done: bool) -> El {
    let b = view().key(format!("check:{done}")).s(move |s| {
        let s = s
            .w(20)
            .h(20)
            .radius(10)
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .border_width(1.5)
            .transition(Prop::Background, 160.0, Easing::EaseOut)
            .transition(Prop::BorderColor, 160.0, Easing::EaseOut);
        if done {
            s.bg(ui::GREEN).border_color(ui::GREEN)
        } else {
            s.bg("rgba(var(--ink),0)")
                .border_color("rgba(var(--ink),0.32)")
                .group_hover(StateStyle::new().border_color(ui::BLUE))
        }
    });
    if done {
        b.child(
            fluent_glyph(G_CHECK, 11.0, "#fff")
                .s(|s| {
                    s.transition(Prop::Transform, 240.0, Easing::EaseOut).transition(
                        Prop::Opacity,
                        160.0,
                        Easing::EaseOut,
                    )
                })
                .motion_from(MotionValues::new().opacity(0).transform(Transform::scale(0.3))),
        )
    } else {
        b.child(fluent_glyph(G_CHECK, 10.0, ui::BLUE).s(|s| {
            s.opacity(0)
                .group_hover(StateStyle::new().opacity(0.6))
                .transition(Prop::Opacity, 120.0, Easing::EaseOut)
        }))
    }
}

/// A small square button with a Fluent glyph (a row's edit and remove, the footer's).
fn glyph_button(code: u32, size: f32, color: &'static str, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(move |s| {
            s.w(size)
                .h(size)
                .radius(6)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.1)"))
                .active(StateStyle::new().transform(Transform::scale(0.9)))
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .transition(Prop::Transform, 90.0, Easing::EaseOut)
        })
        .child(fluent_glyph(code, (size * 0.46).round(), color))
}

/// A row's edit and remove buttons, shown while the pointer is on the row.
fn row_actions(kind: Kind, i: usize) -> El {
    row()
        .s(|s| {
            s.shrink(0)
                .opacity(0)
                .group_hover(StateStyle::new().opacity(1))
                .transition(Prop::Opacity, 120.0, Easing::EaseOut)
        })
        .child(glyph_button(G_EDIT, 26.0, ui::MUTED, move || start_edit(kind, i)))
        .child(glyph_button(G_DELETE, 26.0, ui::MUTED, move || remove(kind, i)))
}

fn flame(size: f32, color: &str) -> El {
    svg(
        Svg::new("0 0 24 24").shape(path(crate::ui::lucide::FLAME).fill(color)),
        size,
        size,
    )
    .s(|s| s.shrink(0))
}

/// A routine's streak: lit once today is done (an amber flame, the number in the text colour),
/// grey while today is still to do.
fn streak_badge(n: u32, lit: bool) -> El {
    let (flame_color, number) = if lit { (FLAME, ui::TEXT) } else { (ui::MUTED, ui::MUTED) };
    row()
        .s(move |s| {
            s.shrink(0)
                .gap(3)
                .align(Align::Center)
                .h(20)
                .padding((0.0, 7.0))
                .radius(10)
                .bg(if lit {
                    // A faint amber wash: the number on it keeps 4.5:1 in light and dark.
                    "rgba(var(--warn),0.1)"
                } else {
                    "rgba(var(--ink),0.06)"
                })
                .transition(Prop::Background, 200.0, Easing::EaseOut)
        })
        .child(flame(11.0, flame_color))
        .child(label(n.to_string(), 11, number).s(|s| s.weight(700).tabular().line_height(1.0)))
}

fn row_style(s: Style) -> Style {
    s.row()
        .relative()
        .h(38)
        .gap(10)
        .padding(Sides::x(8.0).right(4.0))
        .radius(8)
        .align(Align::Center)
        .cursor(Cursor::Pointer)
        .group()
        .hover(StateStyle::new().bg("rgba(var(--ink),0.055)"))
        .transition(Prop::Background, 120.0, Easing::EaseOut)
}

fn item_text(text: &str, done: bool) -> El {
    nowrap(text.to_string(), 13.0, if done { ui::MUTED } else { ui::TEXT }).s(move |s| {
        s.flex(1)
            .min_w(0)
            .strike(done)
            .transition(Prop::Foreground, 160.0, Easing::EaseOut)
    })
}

fn edit_field(u: &Ui) -> El {
    input_with(
        EDIT_ID,
        &u.edit_text,
        "Treść",
        InputOptions {
            on_submit: Some(Rc::new(commit_edit)),
            max_len: Some(200),
            height: 32.0,
            font: 13.0,
            pad: 10.0,
            style: Some(Style::new().flex(1).min_w(0).radius(6)),
            ..InputOptions::default()
        },
        |v| set_ui(|u| u.edit_text = v),
    )
}

/// A row open for editing: the field, save and cancel.
fn edit_row(u: &Ui, key: String) -> El {
    row()
        .key(key)
        .s(|s| s.h(40).gap(4).padding(Sides::x(4.0)).align(Align::Center))
        .child(edit_field(u))
        .child(glyph_button(G_CHECK, 28.0, ui::GREEN, || commit_edit(ui().edit_text)))
        .child(glyph_button(G_CANCEL, 28.0, ui::MUTED, cancel_edit))
}

fn task_row(i: usize, t: &Task, u: &Ui) -> El {
    let key = format!("task:{i}");
    if u.editing == Some((Kind::Task, i)) {
        return edit_row(u, key);
    }
    pressable()
        .key(key)
        .on_click(move || toggle(Item::Task(i)))
        .on_context_menu(move |p| open_menu(Kind::Task, i, p.x, p.y))
        .s(row_style)
        .child(check_box(t.done))
        .child(item_text(&t.text, t.done))
        .child(row_actions(Kind::Task, i))
}

fn routine_row(i: usize, r: &Routine, today: i64, u: &Ui) -> El {
    let key = format!("routine:{i}");
    if u.editing == Some((Kind::Routine, i)) {
        return edit_row(u, key);
    }
    let done = r.done_on(today);
    let streak = r.streak(today);
    pressable()
        .key(key)
        .on_click(move || toggle(Item::Routine(i)))
        .on_context_menu(move |p| open_menu(Kind::Routine, i, p.x, p.y))
        .s(row_style)
        .child(check_box(done))
        .child(item_text(&r.text, done))
        .child((streak >= 2).then(|| streak_badge(streak, done)))
        .child(view().s(|s| s.w(4).shrink(0)))
}

fn section(title: &str, count: Option<String>) -> El {
    row()
        .s(|s| {
            s.h(26)
                .padding(Sides::x(8.0))
                .margin(Sides::all(0.0).top(4.0))
                .align(Align::Center)
                .justify(Justify::Between)
        })
        .child(label(title.to_string(), 12, ui::MUTED).s(|s| s.weight(600)))
        .child(count.map(|c| label(c, 11, ui::MUTED).s(|s| s.tabular())))
}

fn empty_state(icon: El, heading: &str, text: &str) -> El {
    column()
        .s(|s| s.align(Align::Center).gap(6).padding((20.0, 18.0)))
        .child(
            view()
                .s(|s| {
                    s.w(52)
                        .h(52)
                        .radius(26)
                        .margin(Sides::all(0.0).bottom(6.0))
                        .bg("rgba(var(--ink),0.06)")
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(icon),
        )
        .child(label(heading.to_string(), 14, ui::TEXT).s(|s| s.weight(600)))
        .child(
            label(text.to_string(), 12, ui::MUTED).s(|s| s.max_w(300).text_align(TextAlign::Center).line_height(1.45)),
        )
}

fn all_done_banner(routines: bool) -> El {
    row()
        .key("all-done")
        .s(|s| {
            s.gap(12)
                .align(Align::Center)
                .padding((10.0, 12.0))
                .margin(Sides::all(0.0).bottom(2.0))
                .radius(10)
                .bg("rgba(var(--good),0.12)")
                .border_width(1)
                .border_color("rgba(var(--good),0.28)")
                .transition(Prop::Opacity, 200.0, Easing::EaseOut)
                .transition(Prop::Transform, 280.0, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0).transform(Transform::scale(0.94)))
        .child(
            view()
                .s(|s| {
                    s.w(30)
                        .h(30)
                        .radius(15)
                        .shrink(0)
                        .bg(ui::GREEN)
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(fluent_glyph(G_CHECK, 14.0, "#fff")),
        )
        .child(
            column()
                .s(|s| s.gap(1).flex(1).min_w(0))
                .child(label("Wszystko na dziś zrobione", 13, ui::TEXT).s(|s| s.weight(650)))
                .child(nowrap(
                    if routines {
                        "Dobra robota. Rutyny wrócą jutro."
                    } else {
                        "Dobra robota. Lista jest czysta."
                    },
                    11.5,
                    ui::MUTED,
                )),
        )
}

// ---------------------------------------------------------------- pages

fn today_page(day: &Day, u: &Ui) -> El {
    let mut out = column().s(|s| s.gap(1).padding((4.0, PAD - 8.0)));
    if day.total() == 0 {
        let has_routines = ctx().is_some_and(|c| !todo::routines(&c).is_empty());
        return out.child(empty_state(
            crate::ui::lucide::icon("list-checks", 24.0, ui::MUTED, 1.8),
            if has_routines {
                "Na dziś nic"
            } else {
                "Lista jest pusta"
            },
            if has_routines {
                "Żadna rutyna nie wypada dziś. Wpisz zadanie powyżej i naciśnij Enter."
            } else {
                "Wpisz zadanie powyżej i naciśnij Enter. To, co robisz regularnie, dodaj w zakładce Rutyny."
            },
        ));
    }
    if day.all_done() {
        out = out.child(all_done_banner(!day.routines.is_empty()));
    }
    if !day.routines.is_empty() {
        let done = day.routines.iter().filter(|(_, r)| r.done_on(day.today)).count();
        out = out.child(section(
            "Rutyny na dziś",
            Some(format!("{done}/{}", day.routines.len())),
        ));
        for (i, r) in &day.routines {
            out = out.child(routine_row(*i, r, day.today, u));
        }
    }
    let open: Vec<&(usize, Task)> = day.tasks.iter().filter(|(_, t)| !t.done).collect();
    let done: Vec<&(usize, Task)> = day.tasks.iter().filter(|(_, t)| t.done).collect();
    if !open.is_empty() {
        out = out.child(section("Zadania", Some(open.len().to_string())));
        for (i, t) in open {
            out = out.child(task_row(*i, t, u));
        }
    }
    if !done.is_empty() {
        let hidden = u.hide_done;
        out = out.child(
            pressable()
                .on_click(|| set_ui(|u| u.hide_done = !u.hide_done))
                .s(|s| {
                    s.row()
                        .h(28)
                        .gap(8)
                        .padding(Sides::x(8.0))
                        .margin(Sides::all(0.0).top(4.0))
                        .radius(6)
                        .align(Align::Center)
                        .align_self(Align::Start)
                        .cursor(Cursor::Pointer)
                        .hover(StateStyle::new().bg("rgba(var(--ink),0.06)"))
                })
                .child(fluent_glyph(if hidden { G_RIGHT } else { G_OPEN }, 9.0, ui::MUTED))
                .child(label(format!("Ukończone · {}", done.len()), 12, ui::MUTED).s(|s| s.weight(600))),
        );
        if !hidden {
            for (i, t) in done {
                out = out.child(task_row(*i, t, u));
            }
        }
    }
    out
}

fn day_pill(i: usize, d: usize, on: bool, today: bool) -> El {
    pressable()
        .on_click(move || {
            if let Some(c) = ctx() {
                todo::toggle_routine_day(&c, i, d);
            }
        })
        .s(move |s| {
            s.w(24)
                .h(24)
                .radius(12)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(if on { ui::BLUE } else { "rgba(var(--ink),0.06)" })
                .border_width(1)
                .border_color(if today {
                    "rgba(var(--ink),0.5)"
                } else {
                    "rgba(var(--ink),0)"
                })
                .hover(StateStyle::new().transform(Transform::scale(1.08)))
                .active(StateStyle::new().transform(Transform::scale(0.92)))
                .transition(Prop::Background, 140.0, Easing::EaseOut)
                .transition(Prop::Transform, 100.0, Easing::EaseOut)
        })
        // On the accent, the panel's own colour reads in both looks (a light accent on dark).
        .child(label(DAY_LETTERS[d], 10.5, if on { "var(--surface)" } else { ui::MUTED }).s(|s| s.weight(700)))
}

fn mark_dot(m: Mark) -> El {
    let (bg, border) = match m {
        Mark::Done => (ui::GREEN, ui::GREEN),
        Mark::Missed => ("rgba(var(--ink),0.22)", "rgba(var(--ink),0)"),
        Mark::Off => ("rgba(var(--ink),0.06)", "rgba(var(--ink),0)"),
        Mark::Open => ("rgba(var(--ink),0)", "rgba(var(--ink),0.45)"),
    };
    view().s(move |s| s.w(8).h(8).radius(4).bg(bg).border_width(1).border_color(border))
}

fn routine_card(i: usize, r: &Routine, today: i64, u: &Ui) -> El {
    let streak = r.streak(today);
    let top = if u.editing == Some((Kind::Routine, i)) {
        row()
            .s(|s| s.gap(4).align(Align::Center))
            .child(edit_field(u))
            .child(glyph_button(G_CHECK, 28.0, ui::GREEN, || commit_edit(ui().edit_text)))
            .child(glyph_button(G_CANCEL, 28.0, ui::MUTED, cancel_edit))
    } else {
        row()
            .s(|s| s.gap(8).h(28).align(Align::Center))
            .child(nowrap(r.text.clone(), 13.0, ui::TEXT).s(|s| s.flex(1).min_w(0).weight(600)))
            .child((streak >= 1).then(|| streak_badge(streak, r.done_on(today))))
            .child(row_actions(Kind::Routine, i))
    };
    let pills = row()
        .s(|s| s.gap(4).align(Align::Center))
        .children((0..7).map(|d| day_pill(i, d, r.days & (1 << d) != 0, d == todo::weekday(today))));
    let week = column()
        .s(|s| s.gap(4).align(Align::End))
        .child(
            row()
                .s(|s| s.gap(3).align(Align::Center))
                .children(r.marks(today, 7).into_iter().map(mark_dot)),
        )
        .child(label(r.schedule(), 10.5, ui::MUTED));
    column()
        .key(format!("routine-card:{i}"))
        .on_context_menu(move |p| open_menu(Kind::Routine, i, p.x, p.y))
        .s(|s| {
            s.gap(8)
                .padding(Sides::x(12.0).top(8.0).bottom(10.0))
                .radius(10)
                .bg("rgba(var(--ink),0.04)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.07)")
                .group()
                .transition(Prop::Opacity, 160.0, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0))
        .child(top)
        .child(
            row()
                .s(|s| s.align(Align::Center).justify(Justify::Between).gap(8))
                .child(pills)
                .child(week),
        )
}

fn schedule_chip(text: &str, days: u8, chosen: bool) -> El {
    pressable()
        .on_click(move || set_ui(|u| u.new_days = days))
        .s(move |s| {
            s.h(26)
                .padding(Sides::x(11.0))
                .radius(13)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(if chosen {
                    "rgba(var(--ink),0.13)"
                } else {
                    "rgba(var(--ink),0.04)"
                })
                .border_width(1)
                .border_color(if chosen {
                    "rgba(var(--ink),0.18)"
                } else {
                    "rgba(var(--ink),0.07)"
                })
                .hover(StateStyle::new().bg("rgba(var(--ink),0.1)"))
                .transition(Prop::Background, 120.0, Easing::EaseOut)
        })
        .child(label(text.to_string(), 11.5, if chosen { ui::TEXT } else { ui::MUTED }).s(|s| s.weight(600)))
}

fn routines_page(routines: &[Routine], today: i64, u: &Ui) -> El {
    let mut out = column().s(|s| s.gap(8).padding((6.0, PAD)));
    if routines.is_empty() {
        return out.child(empty_state(
            crate::ui::lucide::icon("repeat", 24.0, ui::MUTED, 1.8),
            "Brak rutyn",
            "Rutyny wracają same: codziennie, w dni robocze albo w wybrane dni. Odhaczasz je w zakładce Dziś, a lista liczy serię dni z rzędu.",
        ));
    }
    for (i, r) in routines.iter().enumerate() {
        out = out.child(routine_card(i, r, today, u));
    }
    out
}

// ---------------------------------------------------------------- frame

fn header(c: &Ctx, day: &Day) -> El {
    let (done, total) = (day.done(), day.total());
    let all = day.all_done();
    let share = if total == 0 { 0.0 } else { done as f64 / total as f64 };
    let center = if all {
        fluent_glyph(G_CHECK, 15.0, ui::GREEN)
            .key("ring-done")
            .s(|s| s.transition(Prop::Transform, 260.0, Easing::EaseOut))
            .motion_from(MotionValues::new().transform(Transform::scale(0.3)))
    } else {
        label(format!("{done}/{total}"), 11.5, ui::TEXT).s(|s| s.weight(700).tabular())
    };
    let status = if total == 0 {
        todo::date_label(now_ms())
    } else if all {
        format!("Wszystko zrobione · {}", todo::date_label(now_ms()))
    } else {
        format!("Do zrobienia: {} · {}", day.left(), todo::date_label(now_ms()))
    };
    row()
        .s(|s| {
            s.gap(12)
                .align(Align::Center)
                .padding(Sides::x(PAD).top(PAD).bottom(12.0))
                .shrink(0)
        })
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(2))
                .child(nowrap(title(c), 18.0, ui::TEXT).s(|s| s.weight(700)))
                .child(nowrap(status, 12.0, ui::MUTED)),
        )
        .child(
            view()
                .s(|s| {
                    s.w(46)
                        .h(46)
                        .shrink(0)
                        .relative()
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(view().s(|s| s.absolute().left(0).top(0)).child(ring(
                    share,
                    46.0,
                    if all { ui::GREEN } else { ui::BLUE },
                )))
                .child(center),
        )
}

fn tab(name: &str, badge: String, on: bool, page: Page) -> El {
    pressable()
        .on_click(move || show_page(page))
        .s(move |s| {
            s.flex(1)
                .row()
                .h(30)
                .gap(6)
                .radius(7)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(if on {
                    "rgba(var(--ink),0.12)"
                } else {
                    "rgba(var(--ink),0)"
                })
                .hover(StateStyle::new().bg(if on {
                    "rgba(var(--ink),0.14)"
                } else {
                    "rgba(var(--ink),0.06)"
                }))
                .transition(Prop::Background, 140.0, Easing::EaseOut)
        })
        .child(label(name.to_string(), 12.5, if on { ui::TEXT } else { ui::MUTED }).s(|s| s.weight(600)))
        .child(label(badge, 11, ui::MUTED).s(|s| s.tabular()))
}

fn tabs(u: &Ui, day: &Day, routines: usize) -> El {
    row()
        .s(|s| {
            s.gap(2)
                .padding(3)
                .margin(Sides::x(PAD).bottom(12.0))
                .radius(10)
                .bg("rgba(var(--ink),0.05)")
                .shrink(0)
        })
        .child(tab(
            "Dziś",
            format!("{}/{}", day.done(), day.total()),
            u.page == Page::Today,
            Page::Today,
        ))
        .child(tab(
            "Rutyny",
            routines.to_string(),
            u.page == Page::Routines,
            Page::Routines,
        ))
}

fn add_field(u: &Ui) -> El {
    let routines = u.page == Page::Routines;
    let field = input_with(
        ADD_ID,
        &u.draft,
        if routines { "Dodaj rutynę" } else { "Dodaj zadanie" },
        InputOptions {
            on_submit: Some(Rc::new(submit_draft)),
            max_len: Some(200),
            height: 40.0,
            font: 13.0,
            pad: 38.0,
            style: Some(
                Style::new()
                    .w(Length::Pct(100.0))
                    .radius(9)
                    .border_color("rgba(var(--ink),0.1)")
                    .focus(
                        StateStyle::new()
                            .bg("rgba(var(--ink),0.09)")
                            .border_color("rgba(var(--ink),0.16)"),
                    ),
            ),
            ..InputOptions::default()
        },
        |v| set_ui(|u| u.draft = v),
    );
    let mut out = column().s(|s| s.padding(Sides::x(PAD)).gap(8).shrink(0)).child(
        view().s(|s| s.relative()).child(field).child(
            view()
                .s(|s| s.absolute().left(13).top(13).pointer_none())
                .child(fluent_glyph(G_ADD, 14.0, ui::BLUE)),
        ),
    );
    if routines {
        let custom = ![DAILY, WORKDAYS, WEEKEND].contains(&u.new_days);
        out = out.child(
            row()
                .s(|s| s.gap(6).align(Align::Center))
                .child(fluent_glyph(G_REPEAT, 12.0, ui::MUTED).s(|s| s.margin(Sides::all(0.0).right(2.0))))
                .child(schedule_chip("Codziennie", DAILY, u.new_days == DAILY || custom))
                .child(schedule_chip("Dni robocze", WORKDAYS, u.new_days == WORKDAYS))
                .child(schedule_chip("Weekendy", WEEKEND, u.new_days == WEEKEND)),
        );
    }
    out
}

fn footer(u: &Ui, day: &Day) -> El {
    let done_tasks = day.tasks.iter().filter(|(_, t)| t.done).count();
    let left = if u.page == Page::Today && done_tasks > 0 {
        pressable()
            .on_click(|| {
                if let Some(c) = ctx() {
                    todo::clear_done(&c);
                }
            })
            .s(|s| {
                s.row()
                    .h(30)
                    .gap(8)
                    .padding(Sides::x(10.0))
                    .radius(6)
                    .align(Align::Center)
                    .cursor(Cursor::Pointer)
                    .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
            })
            .child(fluent_glyph(G_CLEAR, 12.0, ui::MUTED))
            .child(label(format!("Wyczyść ukończone ({done_tasks})"), 12, ui::TEXT))
    } else {
        nowrap(
            if u.page == Page::Routines {
                "Kliknij dzień, aby go włączyć lub wyłączyć"
            } else {
                "Enter dodaje · prawy przycisk: więcej"
            },
            11.0,
            ui::MUTED,
        )
        .s(|s| s.padding(Sides::x(10.0)).flex(1).min_w(0))
    };
    row()
        .s(|s| {
            s.h(46)
                .shrink(0)
                .padding(Sides::x(8.0))
                .align(Align::Center)
                .justify(Justify::Between)
                .bg("rgba(var(--ink),0.03)")
                .border_color("rgba(var(--ink),0.07)")
                .border_width(Sides::all(0.0).top(1.0))
        })
        .child(left)
        .child(glyph_button(G_SETTINGS, 30.0, ui::MUTED, open_settings))
}

fn menu_item(glyph: u32, text: &str, danger: bool, on_click: impl Fn() + 'static) -> El {
    let color = if danger { ui::DANGER } else { ui::TEXT };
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
        .child(fluent_glyph(glyph, 13.0, color))
        .child(nowrap(text.to_string(), 12.5, color))
}

fn menu_items(c: &Ctx, m: &RowMenu) -> Vec<El> {
    let (kind, i) = (m.kind, m.index);
    let len = match kind {
        Kind::Task => todo::tasks(c).len(),
        Kind::Routine => todo::routines(c).len(),
    };
    if i >= len {
        return Vec::new();
    }
    let mut items = vec![menu_item(G_EDIT, "Edytuj", false, move || start_edit(kind, i))];
    if i > 0 {
        items.push(menu_item(G_UP, "Przenieś wyżej", false, move || shift(kind, i, -1)));
    }
    if i + 1 < len {
        items.push(menu_item(G_DOWN, "Przenieś niżej", false, move || shift(kind, i, 1)));
    }
    if kind == Kind::Task {
        items.push(menu_item(G_REPEAT, "Powtarzaj codziennie", false, move || {
            if let Some(c) = ctx() {
                todo::task_to_routine(&c, i);
            }
            close_menu();
        }));
    }
    items.push(menu_item(G_DELETE, "Usuń", true, move || remove(kind, i)));
    items
}

/// The row's small menu over the panel, and the catcher behind it that closes it.
fn overlay(c: &Ctx, u: &Ui) -> Option<El> {
    let m = u.menu.as_ref()?;
    let items = menu_items(c, m);
    if items.is_empty() {
        return None;
    }
    let (w, h) = with(|s| s.size);
    let height = items.len() as f32 * 33.0 + 10.0;
    let x = m.x.min(w - MENU_W - 8.0).max(8.0);
    let y = (if m.y + height > h - 8.0 { m.y - height } else { m.y }).max(8.0);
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
        .children(items);
    Some(
        pressable()
            .on_click(close_menu)
            .on_context_menu(|_| close_menu())
            .s(|s| s.absolute().inset(0).z(5))
            .child(view().s(move |s| s.absolute().left(x).top(y)).child(menu)),
    )
}

fn panel() -> El {
    let Some(c) = ctx() else {
        return view().id(PANEL_ID).s(|s| s.w(WIDTH).h(1));
    };
    let u = ui();
    let day = Day::read(&c);
    let routines = todo::routines(&c);
    let body = match u.page {
        Page::Today => today_page(&day, &u),
        Page::Routines => routines_page(&routines, day.today, &u),
    };
    let max_list = u.max_list;
    column()
        .id(PANEL_ID)
        .key(format!("todo-panel-{}", u.opened))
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
                .transition(Prop::Opacity, 140.0, Easing::EaseOut)
                .transition(Prop::Transform, 220.0, Easing::EaseOut)
        })
        .motion_from(
            MotionValues::new()
                .opacity(0)
                .transform(Transform::translate(0.0, 14.0)),
        )
        .child(header(&c, &day))
        .child(tabs(&u, &day, routines.len()))
        .child(add_field(&u))
        .child(
            scroll()
                .key(format!("todo-scroll-{:?}", u.page))
                .s(move |s| s.max_h(max_list).shrink(1).min_h(0).margin(Sides::all(0.0).top(6.0)))
                .child(body)
                .child(view().s(|s| s.h(10))),
        )
        .child(footer(&u, &day))
        .child(overlay(&c, &u))
}

fn flyout_view() -> El {
    view().child(panel())
}

/// The panel alone for the to-do widget `instance` (mounted), for offscreen captures: `page` is
/// "" (today), "routines" or "menu" (today with a row's menu open).
#[cfg(debug_assertions)]
pub fn capture_view(instance: &str, page: &str) -> El {
    CAPTURE.with(|c| c.set(true));
    with(|s| {
        s.instance = instance.to_string();
        s.size = (WIDTH, 640.0);
    });
    set_ui(|u| {
        u.page = if page == "routines" {
            Page::Routines
        } else {
            Page::Today
        };
        if page == "menu" {
            u.menu = Some(RowMenu {
                kind: Kind::Task,
                index: 1,
                x: 150.0,
                y: 300.0,
            });
        }
    });
    view().s(|s| s.padding(8)).child(panel())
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

/// Above the dock (never over it), centred on the tile, kept on screen.
fn place() {
    let (win, (w, h), scale, area, cursor_x, anchor) =
        with(|s| (s.window.clone(), s.size, s.scale, s.area, s.cursor_x, s.anchor.clone()));
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 {
        return;
    }
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    let center = DockWindow::node_center(&anchor).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(Some(&anchor), width, height, gap, area, Some(center), 56.0);
    let changed = with(|s| {
        let changed = s.last_bounds != (x, y, width, height);
        s.last_bounds = (x, y, width, height);
        changed
    });
    if changed {
        win.set_bounds(x, y, width, height);
    }
}

fn on_anchor() -> bool {
    let anchor = with(|s| s.anchor.clone());
    !anchor.is_empty() && DockWindow::pointer_on(&anchor)
}

fn on_key(vk: u32) {
    let u = ui();
    if vk == VK_ESCAPE.0 as u32 {
        if u.menu.is_some() {
            close_menu();
        } else if u.editing.is_some() {
            cancel_edit();
        } else {
            close_todo_flyout();
        }
        return;
    }
    // Typing anywhere in the panel types into the field at the top.
    if u.editing.is_none()
        && let Some(w) = with(|s| s.window.clone())
    {
        focus_id(&w, ADD_ID);
    }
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
            crate::log::write(format_args!("[todo-flyout] {error}"));
            return None;
        }
    };
    window.on_key(on_key);
    // Light dismiss: the panel is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if active || !todo_flyout_open() || on_anchor() {
            return;
        }
        close_todo_flyout();
    });
    // The dock takes no activation: a press on it closes the panel, except on the tile itself
    // (that click's toggle puts it away).
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !todo_flyout_open() {
            return;
        }
        let anchor = with(|s| s.anchor.clone());
        if !anchor.is_empty() && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_todo_flyout();
    }));
    with(|s| s.window = Some(window.clone()));
    Some(window)
}

/// Opens the list of the to-do widget `instance` above its tile `anchor` (the tile's node id), or
/// closes it when it is open for that widget already.
pub fn toggle_todo_flyout(instance: &str, anchor: &str) {
    if todo_flyout_open() && with(|s| s.instance == instance) {
        return close_todo_flyout();
    }
    open_todo_flyout(instance, anchor);
}

pub fn open_todo_flyout(instance: &str, anchor: &str) {
    let Some(win) = window() else { return };
    hide_tip();
    let (cx, cy) = DockWindow::node_screen_rect(anchor)
        .map(|r| (r.x + r.width / 2, r.y + r.height / 2))
        .unwrap_or_else(cursor_pos);
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    // A short screen gets a shorter list: the dock, the panel's frame and a margin stay free.
    let room = (area.height as f32 / scale - 420.0).max(160.0);
    with(|s| {
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
        s.anchor = anchor.to_string();
        s.instance = instance.to_string();
    });
    set_input_value(ADD_ID, "");
    set_ui(|u| {
        *u = Ui {
            max_list: MAX_LIST.min(room),
            opened: u.opened.wrapping_add(1),
            ..Ui::default()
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
    win.activate();
    if !win.is_focused() {
        take_foreground(win.hwnd());
    }
    focus_id(&win, ADD_ID);
    OPEN.with(|o| o.set(instance.to_string()));
}

pub fn close_todo_flyout() {
    let (win, shown) = with(|s| {
        let shown = std::mem::take(&mut s.shown);
        s.last_bounds = (0, 0, 0, 0);
        s.anchor.clear();
        (s.window.clone(), shown)
    });
    if shown && let Some(w) = win {
        w.show(false);
    }
    set_ui(|u| {
        u.menu = None;
        u.editing = None;
    });
    OPEN.with(|o| o.update_if_changed(|o| o.clear()));
}

pub fn todo_flyout_open() -> bool {
    with(|s| s.shown)
}

/// Whether the panel is open for the to-do widget `instance` (its tile shows it).
pub fn open_for(instance: &str) -> bool {
    OPEN.with(|o| *o.get() == instance)
}

/// Development: opens the panel of the to-do widget `instance` on screen (no dock), types into
/// it, adds, ticks and edits through the window's own input path, and closes it with Esc,
/// printing what each step left. 0 when all held.
#[cfg(debug_assertions)]
pub fn live_test(instance: &str) -> i32 {
    crate::theme::follow_look();
    open_todo_flyout(instance, "todo-test");
    let Some(win) = with(|s| s.window.clone()) else {
        return 1;
    };
    let fails = Rc::new(Cell::new(0));
    let check = {
        let fails = fails.clone();
        move |what: &str, ok: bool| {
            println!("{} {what}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                fails.set(fails.get() + 1);
            }
        }
    };
    let type_text = |w: &Window, text: &str| {
        for c in text.chars() {
            w.simulate_char(c);
        }
        w.render_now();
    };
    let w = win.clone();
    rt::set_timeout(1500, move || {
        let Some(c) = ctx() else {
            check("the widget is mounted", false);
            return rt::quit(1);
        };
        check("opens shown", todo_flyout_open());
        type_text(&w, "Kupić mleko");
        check(
            &format!("typing goes to the field ({:?})", ui().draft),
            ui().draft == "Kupić mleko",
        );
        w.simulate_key(VK_RETURN.0 as u32);
        w.render_now();
        let tasks = todo::tasks(&c);
        check(
            "Enter adds the task, open",
            tasks.last().is_some_and(|t| t.text == "Kupić mleko" && !t.done),
        );
        check("…and empties the field", ui().draft.is_empty());
        w.simulate_key(VK_RETURN.0 as u32);
        check(
            "Enter on an empty field adds nothing",
            todo::tasks(&c).len() == tasks.len(),
        );
        let last = tasks.len() - 1;
        toggle(Item::Task(last));
        check("a click ticks it", todo::tasks(&c)[last].done);
        start_edit(Kind::Task, 0);
        type_text(&w, " (pilne)");
        w.simulate_key(VK_RETURN.0 as u32);
        let first = todo::tasks(&c)[0].text.clone();
        check(
            &format!("editing renames it ({first:?})"),
            first.ends_with(" (pilne)") && ui().editing.is_none(),
        );
        show_page(Page::Routines);
        set_ui(|u| u.new_days = WORKDAYS);
        w.render_now();
        focus_id(&w, ADD_ID);
        type_text(&w, "Spacer");
        w.simulate_key(VK_RETURN.0 as u32);
        let routine = todo::routines(&c).last().cloned();
        check(
            "on Rutyny, Enter adds a routine with the chosen days",
            routine.is_some_and(|r| r.text == "Spacer" && r.days == WORKDAYS),
        );
        start_edit(Kind::Task, 1);
        w.simulate_key(VK_ESCAPE.0 as u32);
        check(
            "Esc cancels an edit first",
            ui().editing.is_none() && todo_flyout_open(),
        );
        w.simulate_key(VK_ESCAPE.0 as u32);
        check("Esc closes the panel", !todo_flyout_open());
        rt::quit(if fails.get() == 0 { 0 } else { 1 });
    });
    rt::run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_starts_on_today_with_daily_routines() {
        let u = Ui::default();
        assert_eq!(u.page, Page::Today);
        assert_eq!(u.new_days, DAILY);
        assert!(u.editing.is_none() && u.menu.is_none());
    }
}
