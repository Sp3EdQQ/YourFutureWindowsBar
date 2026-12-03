//! Port of `src/dock/Dock.tsx`: the dock's view. The same view draws the second bar along the
//! opposite screen edge (`Bar::Second`, crate::dock::opposite) and the dock's second row of
//! widgets ("drugie piętro").

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{
    DOCK_UI, WIDGET_DRAG_PREFIX, confirm_remove_widget, drop_side, open_widget_menu, open_widget_settings,
    side_drop_props, widget_drag, widget_drag_props,
};
use crate::config::{self, DockMode, WidgetInstance, WidgetPlace};
use crate::menu::fluent_glyph;
use crate::native::dock_window::Bar;
use crate::services::taskbar_prefs::{Align as TAlign, Edge, dock_align, dock_edge, dock_vertical};
use crate::theme::{COMPACT_PAD, dock_background, ui};
use crate::ui::store::Store;
use crate::ui::{
    Align, Dir, Easing, El, Justify, MotionValues, Prop, Sides, StateStyle, Transform, pct, pressable, text, view,
};
use crate::widgets::host::mount_widget;
use crate::widgets::magnify::{
    RowId, current_extra, dock_count, dock_metrics, dock_room, fixed_group_slots, in_dock_group, magnify_row,
    magnifying, max_extra, note_slot_width, set_app_slots,
};
use crate::widgets::set_full_form;

pub const DOCK_TITLE: &str = "WindowsBar Dock";

/// Where a bar's size goes (main's handler, or the second bar's).
type Report = Rc<dyn Fn(f32, f32)>;

/// What a bar's view keeps between its renders.
struct BarState {
    /// The bar's measured size (logical px).
    measured: (f32, f32),
    reserving: bool,
    /// The length along the bar last reported while reserving the magnified room.
    reported: f32,
    report: Option<Report>,
    /// How far the edit controls may stick out of a widget without leaving the window.
    badge_out: f32,
}

impl Default for BarState {
    fn default() -> Self {
        Self {
            measured: (0.0, 0.0),
            reserving: false,
            reported: 0.0,
            report: None,
            badge_out: 9.0,
        }
    }
}

thread_local! {
    static BARS: RefCell<[BarState; 2]> = RefCell::new([BarState::default(), BarState::default()]);
    /// The bar whose view is being built: the widgets drawn now face its edge.
    static RENDERING: Cell<Bar> = const { Cell::new(Bar::Main) };
}

/// A bar's state. Never call out while in `f`: a report renders the window again at once.
fn with_bar<R>(bar: Bar, f: impl FnOnce(&mut BarState) -> R) -> R {
    let i = match bar {
        Bar::Main => 0,
        Bar::Second => 1,
    };
    BARS.with(|b| f(&mut b.borrow_mut()[i]))
}

/// The screen edge a bar stands on: the dock's, or the opposite one for the second bar.
pub fn bar_edge(bar: Bar) -> Edge {
    match bar {
        Bar::Main => dock_edge(),
        Bar::Second => super::opposite::second_edge(),
    }
}

/// The edge of the bar whose view is being built (the dock's outside a render): what a widget's
/// hover lifts it away from, and where its arrows point.
pub fn render_edge() -> Edge {
    bar_edge(RENDERING.with(Cell::get))
}

/// The bar's size for its window. With the macOS effect a free-floating dock's window keeps the
/// room the magnified icons can take, all the time (resizing it every frame made the dock jump).
fn report_size(bar: Bar) {
    let Some(report) = with_bar(bar, |b| b.report.clone()) else {
        return;
    };
    let ((w, h), reserving) = with_bar(bar, |b| (b.measured, b.reserving));
    if w == 0.0 {
        return;
    }
    let count = dock_count();
    let m = dock_metrics();
    let reserve = if reserving { max_extra(count, &m) } else { 0.0 };
    let extra = if reserving {
        current_extra(RowId::Dock, count, m.slot, 0.0)
    } else {
        0.0
    };
    // Along the dock: its width in a row, its height down a side-edge column.
    let along = if dock_vertical() { h } else { w };
    let mut length = along - extra + reserve;
    if reserving {
        // The measured box and the row's width come from different frames while the icons
        // grow, and on a scaled screen the window's whole pixels move the row under the pointer
        // by a fraction: the size then swung by a pixel or two every frame and the dock shook.
        // The window already keeps the magnified icons' room, so a swing of a few px keeps it.
        let last = with_bar(bar, |b| b.reported);
        length = length.ceil();
        if last > 0.0 && (length - last).abs() < 3.0 {
            length = last;
        }
        with_bar(bar, |b| b.reported = length);
    } else {
        with_bar(bar, |b| b.reported = 0.0);
    }
    if dock_vertical() {
        report(w, length);
    } else {
        report(length, h);
    }
}

/// An edit badge's disc, and the square around it that takes the click (WCAG 2.5.8: 24 px).
const BADGE: f32 = 18.0;
const BADGE_TARGET: f32 = 24.0;

fn edit_badge(background: &str, hover: &str, on_click: impl Fn() + 'static, child: El) -> El {
    let disc = view()
        .s(|s| {
            s.w(BADGE)
                .h(BADGE)
                .radius(BADGE / 2.0)
                .bg(background)
                .border_width(1)
                .border_color("rgba(var(--ink),0.18)")
                .align(Align::Center)
                .justify(Justify::Center)
                .shadow(crate::ui::controls::shadow(0.0, 1.0, 3.0, "#0008"))
                .group_hover(StateStyle::new().transform(Transform::scale(1.12)).bg(hover))
        })
        .child(child);
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.pointer_auto()
                .w(BADGE_TARGET)
                .h(BADGE_TARGET)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .group()
        })
        .child(disc)
}

/// Edit-mode controls: one small bar centred on the widget's edge facing away from the screen edge.
/// The remove badge asks first (`confirm_remove_widget`).
fn edit_badges(id: &str, on_settings: Option<Rc<dyn Fn()>>) -> El {
    let bar = RENDERING.with(Cell::get);
    // `badge_out` is how far the disc may stick out; its click square reaches past it by the rest.
    let out = -(with_bar(bar, |b| b.badge_out) + (BADGE_TARGET - BADGE) / 2.0);
    let edge = bar_edge(bar);
    let vertical = dock_vertical();
    let bar = view().s(|s| {
        let s = s.absolute();
        let s = match edge {
            Edge::Bottom => s.top(out).left(0).right(0),
            Edge::Top => s.bottom(out).left(0).right(0),
            Edge::Left => s.right(out).top(0).bottom(0),
            Edge::Right => s.left(out).top(0).bottom(0),
        };
        // The strip spans the widget; only the buttons take the pointer, the rest drags as before.
        // The click squares touch: the discs keep the 6 px between them.
        s.direction(if vertical { Dir::Column } else { Dir::Row })
            .align(Align::Center)
            .justify(Justify::Center)
            .gap(0)
            .z(10)
            .pointer_none()
    });
    // Named: the question it asks opens on its bar, and a second press on it puts it away.
    let anchor = format!("remove-badge:{id}");
    let remove = {
        let (id, asker) = (id.to_string(), anchor.clone());
        edit_badge(
            ui::DANGER,
            ui::DANGER,
            move || confirm_remove_widget(&id, Some(&asker)),
            view().s(|s| s.w(8).h(2).radius(1).bg("#fff")),
        )
        .id(anchor)
    };
    let bar = bar.child(remove);
    match on_settings {
        Some(f) => bar.child(edit_badge(
            "rgba(58,58,64,0.92)",
            ui::BLUE,
            move || f(),
            fluent_glyph(0xE713, 11.0, "#ffffff"),
        )),
        None => bar,
    }
}

fn widget_slot(instance: &WidgetInstance, editing: bool) -> El {
    let Some(widget) = mount_widget(instance) else {
        return view()
            .key(instance.id.clone())
            .s(|s| {
                s.h(ui::tile::height())
                    .padding(8)
                    .justify(Justify::Center)
                    .radius(ui::tile::RADIUS)
                    .bg(ui::tile::background())
            })
            .child(text(format!("? {}", instance.kind)).s(|s| s.font_size(11).fg(ui::MUTED)));
    };
    // Drag a widget onto another to move it there; a blue bar marks where it will land. Widgets
    // with buttons of their own take the press, so while the widgets window is open (edit mode) a
    // cover over each widget makes the whole of it draggable.
    let side = drop_side(&instance.id);
    let id = instance.id.clone();
    let w2 = widget.clone();
    let dragged = widget_drag().source == instance.id;
    let grouped = config::get(|c| in_dock_group(&instance.id, &c.widgets));
    // On a side edge a minimal widget shows in full beside the dock while the pointer rests on it.
    // Not where the widget opens its own flyout on hover (now playing).
    let peeks = dock_vertical()
        && !editing
        && !grouped
        && !widget.def.side_form_full
        && instance.config.get("hoverFlyout") != Some(&serde_json::Value::Bool(true));
    let slot = pressable().key(instance.id.clone());
    let slot = if editing {
        slot.id(format!("{WIDGET_DRAG_PREFIX}{}", instance.id))
    } else {
        widget_drag_props(slot, &instance.id, WIDGET_DRAG_PREFIX)
    };
    let slot = if peeks {
        let (a, b) = (instance.id.clone(), instance.id.clone());
        slot.on_pointer_move(move |_| crate::menu::widget_peek::peek_widget(&a, true))
            .on_pointer_leave(move || crate::menu::widget_peek::peek_widget(&b, false))
    } else {
        slot
    };
    let slot = slot.on_context_menu(move |_| {
        crate::menu::hide_peek();
        open_widget_menu(&w2)
    });
    // The room for the group's app icons counts the widgets outside it (see `bar_view`). The
    // group's own slots change width on every frame of the magnification, and each width noted
    // rendered every window again: they are not noted.
    let slot = if grouped {
        slot
    } else {
        slot.on_size(move |w, h| note_slot_width(&id, if dock_vertical() { h } else { w }))
    };
    let mut slot = slot
        .s(|s| {
            // The widget's own buttons show the hand; the rest of it is only draggable.
            s.relative()
                .shrink(0)
                .cursor(crate::ui::Cursor::Default)
                .opacity(if dragged { 0.4 } else { 1.0 })
                .transition(Prop::Opacity, 120.0, Easing::EaseOut)
        })
        .child(widget.view(false));
    if editing {
        let w3 = widget.clone();
        let cover = pressable().on_context_menu(move |_| open_widget_menu(&w3)).s(|s| {
            s.absolute()
                .inset(0)
                .radius(ui::tile::RADIUS)
                .cursor(crate::ui::Cursor::Grab)
                .z(5)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.06)"))
        });
        // The cover carries the drag (and the slot keeps its id for the widget's own lookups).
        let cover = widget_drag_props(cover, &instance.id, WIDGET_DRAG_PREFIX);
        slot = slot.child(cover);
    }
    if let Some(side) = side {
        let bar = if dock_vertical() {
            view().s(|s| {
                let s = s.absolute().left(6).right(6).h(3).radius(2).bg(ui::BLUE).z(20);
                if side == "left" { s.top(-5) } else { s.bottom(-5) }
            })
        } else {
            view().s(|s| {
                let s = s.absolute().top(6).bottom(6).w(3).radius(2).bg(ui::BLUE).z(20);
                if side == "left" { s.left(-5) } else { s.right(-5) }
            })
        };
        slot = slot.child(bar);
    }
    if editing {
        let settings: Option<Rc<dyn Fn()>> = if widget.def.settings.is_empty() {
            None
        } else {
            let id = instance.id.clone();
            Some(Rc::new(move || open_widget_settings(&id)))
        };
        slot = slot.child(edit_badges(&instance.id, settings));
    }
    slot
}

/// The dock's view; `on_size` gets the size its window should hug (logical px).
/// A bar's view (the dock's, or the second bar's); `on_size` gets the size its window should hug
/// (logical px).
pub fn dock_view(bar: Bar, on_size: Rc<dyn Fn(f32, f32)>, on_context_menu: Rc<dyn Fn()>) -> El {
    RENDERING.with(|r| r.set(bar));
    let el = bar_view(bar, on_size, on_context_menu);
    RENDERING.with(|r| r.set(Bar::Main));
    el
}

/// A hint in an empty row or bar: where widgets come from.
fn empty_hint(editing: bool, second_bar: bool, vertical: bool) -> El {
    if vertical {
        // No room for words down a side column: a plus.
        return view()
            .s(|s| s.w(24).h(24).align(Align::Center).justify(Justify::Center).opacity(0.6))
            .child(fluent_glyph(0xE710, 12.0, ui::MUTED));
    }
    let words = match (editing, second_bar) {
        (true, _) => "Przeciągnij tu widżet",
        (false, false) => "Puste piętro: przenieś tu widżet z jego menu (prawy przycisk)",
        (false, true) => "Pusty pasek: przenieś tu widżet z jego menu (prawy przycisk)",
    };
    text(words).s(|s| s.font_size(11).fg(ui::MUTED).nowrap().padding(Sides::x(12.0)))
}

fn bar_view(bar: Bar, on_size: Rc<dyn Fn(f32, f32)>, on_context_menu: Rc<dyn Fn()>) -> El {
    // The dock draws its widgets in their dock form.
    set_full_form(false);
    let ui_state = DOCK_UI.with(|s| s.value());
    let editing = ui_state.editing;
    let cfg = config::snapshot();
    let full = cfg.mode == DockMode::Full;
    let main_bar = bar == Bar::Main;
    // `bar` names the bar's box further down.
    let which = bar;
    let edge = bar_edge(bar);
    let vertical = matches!(edge, Edge::Left | Edge::Right);
    let dir = if vertical { Dir::Column } else { Dir::Row };
    // With reserveSpace the window is an AppBar spanning the whole strip; a floating dock sits
    // inside it with its margins, over a strip in the colour of the app in front (the dock's only).
    let docked = cfg.reserves_space();
    let in_strip = docked && !full;
    let strip = in_strip && cfg.strip_follows_app && main_bar;
    let strip_margin = cfg.bottom_margin as f32;
    // The colour of the app in front (services/app_color.rs), read during render so a new colour
    // renders the dock again; the strip shows it through the wipe.
    let strip_color: Option<String> = if strip {
        crate::services::app_color::app_color()
    } else {
        None
    };
    if strip {
        // After this render, as the original's queueMicrotask: the wipe's store is not written mid-render.
        crate::rt::post(move || follow_color(strip_color));
    }
    let strip_base = SWEEP.with(|s| s.get().base.clone());
    // The dock's second row ("drugie piętro") makes the bar twice as thick.
    let two_rows = main_bar && cfg.two_rows;
    let rows = if two_rows { 2.0 } else { 1.0 };
    let thickness = ui::dock::height() * rows;
    let strip_height = strip_margin * 2.0 + 2.0 + thickness as f32 + 4.0;
    // Widgets with nothing to show step aside; edit mode shows them all so they can be reached.
    let visible =
        |w: &WidgetInstance| editing || (!crate::focus::hides(w) && mount_widget(w).is_none_or(|m| !m.hidden()));
    // Each bar and row shows its own widgets; Start and Apps always stand on the dock's row.
    let place = |w: &WidgetInstance| {
        if in_dock_group(&w.id, &cfg.widgets) {
            WidgetPlace::Main
        } else {
            cfg.place_of(w)
        }
    };
    let row_place = if main_bar {
        WidgetPlace::Main
    } else {
        WidgetPlace::Second
    };
    let widgets: Vec<WidgetInstance> = cfg
        .widgets
        .iter()
        .filter(|w| place(w) == row_place && visible(w))
        .cloned()
        .collect();
    let upper: Vec<WidgetInstance> = cfg
        .widgets
        .iter()
        .filter(|w| two_rows && place(w) == WidgetPlace::Upper && visible(w))
        .cloned()
        .collect();
    // Start and Apps form one group, placed like the Windows taskbar's icons.
    let in_group = |w: &WidgetInstance| in_dock_group(&w.id, &cfg.widgets);
    let first_group = widgets.iter().position(in_group);
    let group: Vec<&WidgetInstance> = widgets.iter().filter(|w| in_group(w)).collect();
    let before: Vec<&WidgetInstance> = widgets
        .iter()
        .enumerate()
        .filter(|(i, w)| !in_group(w) && first_group.is_none_or(|g| *i < g))
        .map(|(_, w)| w)
        .collect();
    let after: Vec<&WidgetInstance> = widgets
        .iter()
        .enumerate()
        .filter(|(i, w)| !in_group(w) && first_group.is_some_and(|g| *i > g))
        .map(|(_, w)| w)
        .collect();
    let left = dock_align() == TAlign::Left;
    let right = dock_align() == TAlign::Right;
    // "Juntar widgets": the widgets on each side of the group share one card, with thin dividers.
    // Widgets without a surface of their own (opentaskbar's look) get the same thin dividers.
    let separated = ui::tile::separated();
    let join = cfg.join_widgets || separated;
    let run = |list: &[&WidgetInstance]| -> Vec<El> {
        if !join || list.is_empty() {
            return list.iter().map(|w| widget_slot(w, editing)).collect();
        }
        let mut card = view().key(format!("join-{}", list[0].id)).s(|s| {
            s.direction(dir)
                .align(Align::Center)
                .gap(0)
                .shrink(0)
                .radius(ui::tile::RADIUS)
                .bg(if separated {
                    ui::tile::background()
                } else {
                    ui::tile::BACKGROUND.to_string()
                })
        });
        for (i, w) in list.iter().enumerate() {
            if i > 0 {
                let half = (ui::tile::height() * 0.5).round();
                card = card.child(view().key(format!("div-{}", w.id)).s(|s| {
                    s.w(if vertical { half } else { 1.0 })
                        .h(if vertical { 1.0 } else { half })
                        .shrink(0)
                        .bg(if separated {
                            "rgba(var(--ink),0.16)"
                        } else {
                            "rgba(var(--ink),0.1)"
                        })
                }));
            }
            card = card.child(widget_slot(w, editing));
        }
        vec![card]
    };
    // The free part of each side of the full bar (drop target for dragged widgets).
    let side = |list: &[&WidgetInstance], start: bool| -> El {
        let where_ = if start { "before" } else { "after" };
        let d = widget_drag();
        let marked = !d.source.is_empty() && d.over == format!("side:{where_}");
        let mut v = side_drop_props(view(), start).key(format!("side-{where_}")).s(|s| {
            s.relative()
                .direction(dir)
                .flex(1)
                .basis(0)
                .align_self(Align::Stretch)
                .gap(ui::dock::gap())
                .align(Align::Center)
                .justify(if start { Justify::Start } else { Justify::End })
        });
        v = v.children(run(list));
        if marked {
            v = v.child(view().s(|s| {
                let s = if vertical {
                    s.left(6).right(6).h(3)
                } else {
                    s.top(6).bottom(6).w(3)
                };
                let s = s.absolute().radius(2).bg(ui::BLUE).z(20);
                match (vertical, start) {
                    (true, true) => s.bottom(0),
                    (true, false) => s.top(0),
                    (false, true) => s.right(0),
                    (false, false) => s.left(0),
                }
            }));
        }
        v
    };
    // The window hugging the dock keeps room for the magnified icons.
    let reserving = main_bar && magnifying() && !editing && !docked && !full;
    with_bar(bar, |b| b.reserving = reserving);
    // Room past the widgets' edge facing away from the screen edge, for the edit controls.
    let window_room = if editing && !docked {
        match edge {
            Edge::Bottom => 9.0,
            Edge::Top => 0.0,
            Edge::Left => {
                if full {
                    0.0
                } else {
                    2.0
                }
            }
            Edge::Right => {
                if full {
                    0.0
                } else {
                    9.0
                }
            }
        }
    } else {
        0.0
    };
    let bar_room = if vertical { COMPACT_PAD } else { ui::dock::PADDING } as f32;
    let badge_out = (bar_room + if in_strip { strip_margin } else { window_room } - 1.0).clamp(0.0, 9.0);
    with_bar(bar, |b| {
        b.badge_out = badge_out;
        b.report = Some(on_size.clone());
    });
    crate::rt::set_timeout(0, move || report_size(bar));
    // Room left for the group's app icons; the rest go behind the apps widget's "•••" button.
    let room = dock_room();
    if room.screen > 0.0 && !group.is_empty() {
        let used: f32 = widgets
            .iter()
            .filter(|w| !in_group(w))
            .map(|w| room.widths.get(&w.id).copied().unwrap_or(0.0) + ui::dock::gap() as f32)
            .sum();
        let m = dock_metrics();
        let chrome = (if full { 16.0 } else { ui::dock::PADDING as f32 * 2.0 })
            + if cfg.show_desktop && !editing { 8.0 } else { 0.0 }
            + if full { 0.0 } else { 2.0 * strip_margin }
            + if editing { 11.0 } else { 0.0 }
            + if reserving { max_extra(7, &m) } else { 0.0 };
        let slots = ((room.screen - chrome - used) / m.slot).floor() as i64 - fixed_group_slots() as i64;
        let slots = slots.max(1) as usize;
        if slots != room.app_slots {
            crate::rt::set_timeout(0, move || set_app_slots(slots));
        }
    }
    let group_row = (!group.is_empty()).then(|| {
        let row = view()
            .key("group")
            .s(|s| s.direction(dir).align(Align::Center).gap(0).shrink(0));
        let row = if magnifying() && !editing {
            let anchor = if left {
                0.0
            } else if right {
                1.0
            } else {
                0.5
            };
            magnify_row(
                row,
                RowId::Dock,
                Rc::new(move || crate::widgets::magnify::Row {
                    count: dock_count(),
                    slot: ui::app::slot() as f32,
                    inset: 0.0,
                    anchor,
                }),
                Some(Rc::new(|| report_size(Bar::Main))),
            )
        } else {
            row
        };
        row.children(group.iter().map(|w| widget_slot(w, editing)))
    });
    let along_justify = if left {
        Justify::Start
    } else if right {
        Justify::End
    } else {
        Justify::Center
    };
    let mut content: Vec<El> = Vec::new();
    if !main_bar {
        let mut items = run(&before);
        if items.is_empty() {
            items.push(empty_hint(editing, true, vertical));
        }
        if full {
            content.push(
                view()
                    .key("second-row")
                    .s(|s| {
                        s.direction(dir)
                            .flex(1)
                            .basis(0)
                            .align_self(Align::Stretch)
                            .gap(ui::dock::gap())
                            .align(Align::Center)
                            .justify(along_justify)
                    })
                    .children(items),
            );
        } else {
            content.extend(items);
        }
    } else if !full {
        if left {
            content.extend(group_row);
            content.extend(run(&before));
        } else {
            content.extend(run(&before));
            content.extend(group_row);
        }
        content.extend(run(&after));
    } else if left {
        content.extend(group_row);
        content.extend(run(&before));
        content.push(side(&after, false));
    } else if right {
        // At the end of the full bar: the free room is all before the group.
        content.push(side(&before, true));
        content.extend(group_row);
        content.extend(run(&after));
    } else {
        content.push(side(&before, true));
        content.extend(group_row);
        content.push(side(&after, false));
    }

    let dock_height = ui::dock::height();
    let stacked = two_rows;
    let inner = view()
        .id(if main_bar { "dock-row:main" } else { "dock-row:second" })
        .s(|s| {
            let s = if stacked {
                // One of two rows across the bar: a bar's thickness each, the length the bar's.
                let s = if vertical { s.w(dock_height) } else { s.h(dock_height) };
                if full { s } else { s.shrink(0) }
            } else if full {
                s.basis(0).flex(1)
            } else {
                s.shrink(0)
            };
            let s = s.direction(dir).align(Align::Center).gap(ui::dock::gap());
            // A side-edge column keeps 3 px across (COMPACT_PAD) so its compact tiles get the room.
            if vertical {
                let pad = if full { 8.0 } else { ui::dock::PADDING };
                s.padding(Sides::y(pad as f32).left(COMPACT_PAD as f32).right(COMPACT_PAD as f32))
            } else if full {
                s.padding(
                    Sides::x(8.0)
                        .top(ui::dock::PADDING as f32)
                        .bottom(ui::dock::PADDING as f32),
                )
            } else {
                s.padding(ui::dock::PADDING)
            }
        })
        .children(content);
    // The second row stands on the dock's side away from the screen edge: above a bottom bar,
    // below a top one, beside a side column.
    let rows_box = if stacked {
        let upper_refs: Vec<&WidgetInstance> = upper.iter().collect();
        let mut items = run(&upper_refs);
        if items.is_empty() {
            items.push(empty_hint(editing, false, vertical));
        }
        let upper_row = view()
            .id("dock-row:upper")
            .key("row-upper")
            .s(|s| {
                let s = if vertical { s.w(dock_height) } else { s.h(dock_height) };
                let s = if full { s } else { s.shrink(0) };
                let s = s.direction(dir).align(Align::Center).gap(ui::dock::gap());
                let s = if full { s.justify(along_justify) } else { s };
                if vertical {
                    let pad = if full { 8.0 } else { ui::dock::PADDING };
                    s.padding(Sides::y(pad as f32).left(COMPACT_PAD as f32).right(COMPACT_PAD as f32))
                } else if full {
                    s.padding(
                        Sides::x(8.0)
                            .top(ui::dock::PADDING as f32)
                            .bottom(ui::dock::PADDING as f32),
                    )
                } else {
                    s.padding(ui::dock::PADDING)
                }
            })
            .children(items);
        let upper_first = matches!(edge, Edge::Bottom | Edge::Right);
        let rows = view().key("rows").s(|s| {
            let s = s
                .direction(if vertical { Dir::Row } else { Dir::Column })
                .gap(0)
                .align_self(Align::Stretch)
                .align(if full {
                    Align::Stretch
                } else if left {
                    Align::Start
                } else if right {
                    Align::End
                } else {
                    Align::Center
                });
            if full { s.basis(0).flex(1) } else { s.shrink(0) }
        });
        if upper_first {
            rows.child(upper_row).child(inner)
        } else {
            rows.child(inner).child(upper_row)
        }
    } else {
        inner
    };
    let ctx2 = on_context_menu.clone();
    let mut bar = pressable()
        .on_context_menu(move |_| ctx2())
        .s(|s| {
            let s = s
                .cursor(crate::ui::Cursor::Default)
                .direction(dir)
                .align(Align::Center)
                .gap(0)
                .padding(0);
            let s = if vertical {
                let s = s.w(thickness);
                if full { s.h(pct(100.0)).flex(1) } else { s }
            } else {
                let s = s.h(thickness);
                if full { s.w(pct(100.0)) } else { s }
            };
            let s = s
                .radius(if full { 0.0 } else { ui::dock::radius() })
                .bg_css(&dock_background(cfg.opacity))
                .shrink(0)
                .relative();
            match crate::theme::dock_rim() {
                Some(rim) => s.border_width(1).border_color(rim),
                None => s,
            }
        })
        // The glass sheen along the top edge, under the content and out of the pointer's way.
        .child(crate::theme::dock_sheen().map(|sheen| {
            view().s(move |s| {
                s.absolute()
                    .inset(0)
                    .radius(if full { 0.0 } else { (ui::dock::radius() - 1.0).max(0.0) })
                    .bg_css(&sheen)
                    .pointer_none()
            })
        }))
        .child(rows_box);
    if cfg.show_desktop && !editing && main_bar {
        let ctx3 = on_context_menu.clone();
        // Hovered, the strip lights a slim rounded pill inside the bar rather than a square block
        // over its rounded end: the pill's ends stay clear of the corner's curve at any radius.
        let r = if full { 0.0 } else { ui::dock::radius() as f32 };
        let edge = 2.0f32;
        let curve = if r > edge {
            r - (r * r - (r - edge) * (r - edge)).sqrt()
        } else {
            0.0
        };
        let inset = (curve + 4.0).max(8.0).min(thickness as f32 / 2.0 - 6.0);
        let pill = view().s(move |s| {
            let s = if vertical {
                s.left(inset).right(inset).top(edge).bottom(edge)
            } else {
                s.top(inset).bottom(inset).left(edge).right(edge)
            };
            s.absolute()
                .radius(3)
                .bg("rgba(var(--ink),0)")
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .group_hover(StateStyle::new().bg("rgba(var(--ink),0.16)"))
                .pointer_none()
        });
        bar = bar.child(
            pressable()
                .on_click(|| {
                    crate::native::desktop::toggle_desktop();
                })
                // Files dragged here reveal the desktop to be dropped on.
                .on_file_drag_enter(|_| crate::native::desktop::show_desktop_on_drag(true))
                .on_file_drag_leave(|| crate::native::desktop::show_desktop_on_drag(false))
                .on_context_menu(move |_| ctx3())
                .s(|s| {
                    s.w(if vertical { thickness } else { 8.0 })
                        .h(if vertical { 8.0 } else { thickness })
                        .shrink(0)
                        .justify(Justify::Center)
                        .align(Align::Center)
                        .cursor(crate::ui::Cursor::Default)
                        .relative()
                        .group()
                })
                .child(pill)
                .child(view().s(|s| {
                    s.w(if vertical { 16 } else { 1 })
                        .h(if vertical { 1 } else { 16 })
                        .bg(ui::TEXT)
                        .opacity(0.2)
                })),
        );
    }
    // A free dock's window hugs this box; the edit-mode room for the badges is its padding.
    let measured = view()
        .on_size(move |w, h| {
            with_bar(which, |b| b.measured = (w, h));
            report_size(which);
        })
        .s(|s| {
            let s = if full {
                let s = s.flex(1);
                if vertical { s.w(pct(100.0)) } else { s }
            } else {
                s.shrink(0)
            };
            s.padding(Sides {
                top: Some(if editing && !docked { 9.0 } else { 0.0 }),
                left: Some(if editing && !full && !docked { 9.0 } else { 0.0 }),
                right: Some(if editing && !full && !docked { 2.0 } else { 0.0 }),
                bottom: None,
            })
        })
        .child(bar);
    // The whole window answers a right-click with the bar menu.
    let shown = ui_state.shown;
    let rise = match edge {
        Edge::Bottom => Transform::translate(0.0, 12.0),
        Edge::Top => Transform::translate(0.0, -12.0),
        Edge::Left => Transform::translate(-12.0, 0.0),
        Edge::Right => Transform::translate(12.0, 0.0),
    };
    // Auto-hide slides the dock out over its edge (native/auto_hide.rs), and back.
    let away = (thickness + 2.0 * strip_margin as f64 + 24.0) as f32;
    let slid = match edge {
        Edge::Bottom => Transform::translate(0.0, away),
        Edge::Top => Transform::translate(0.0, -away),
        Edge::Left => Transform::translate(-away, 0.0),
        Edge::Right => Transform::translate(away, 0.0),
    };
    let transform = if ui_state.auto_hidden {
        slid
    } else if shown {
        Transform::IDENTITY
    } else {
        rise
    };
    let ctx4 = on_context_menu.clone();
    pressable()
        .on_context_menu(move |_| ctx4())
        .s(|s| {
            // Invisible while the dock starts (sizes, place and icons settling), then one fade and rise.
            // The root fills the window, as Tarve's root does: the strip spans the whole AppBar.
            let s = s
                .w(pct(100.0))
                .h(pct(100.0))
                .opacity(if shown { 1.0 } else { 0.0 })
                .transform(transform)
                .transition(Prop::Opacity, 180.0, Easing::EaseOut)
                .transition(Prop::Transform, 260.0, Easing::EaseOut)
                .radius(0);
            if in_strip {
                // At the bottom the window reaches 2 px over the app above (stripOverlap); the dock stays put.
                let top = strip_margin + if strip && edge == Edge::Bottom { 2.0 } else { 0.0 };
                let s = s
                    .cursor(crate::ui::Cursor::Default)
                    .flex(1)
                    .direction(dir)
                    .align(Align::Center)
                    .justify(if left {
                        Justify::Start
                    } else if right {
                        Justify::End
                    } else {
                        Justify::Center
                    })
                    .padding(Sides {
                        top: Some(top),
                        left: Some(strip_margin),
                        right: Some(strip_margin),
                        bottom: Some(strip_margin),
                    })
                    .clip();
                match (&strip_base, strip) {
                    (Some(c), true) => s.bg(c.as_str()),
                    _ => s,
                }
            } else {
                s.flex(1)
                    .align(Align::Start)
                    .justify(if reserving && right {
                        Justify::End
                    } else if reserving && !left {
                        Justify::Center
                    } else {
                        Justify::Start
                    })
                    .direction(dir)
                    .cursor(crate::ui::Cursor::Default)
            }
        })
        .child(if strip && edge == Edge::Bottom {
            sweep(strip_height)
        } else {
            None
        })
        .child(measured)
}

/// The strip's colour change: the new colour wipes down from the top over the old one. `base` is
/// what the strip shows; `next` is drawn on top, growing from height 0, and becomes the base when
/// it has covered the strip. `n` keys the wipe so each change starts from the top.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sweep {
    base: Option<String>,
    next: Option<String>,
    n: u64,
}

thread_local! {
    static SWEEP: Store<Sweep> = Store::default();
}

const SWEEP_MS: f32 = 380.0;
/// Height of the soft edge at the front of the wipe, in logical px.
const SWEEP_FEATHER: f32 = 48.0;

fn follow_color(color: Option<String>) {
    SWEEP.with(|s| {
        let now = s.get().clone();
        if color == now.next {
            return;
        }
        let n = now.n + 1;
        // The wipe runs down from the top edge of a bottom strip; on the other edges the colour
        // switches at once, and from or to no colour there is nothing to wipe over.
        let at_once = color.is_none()
            || now.next.is_none()
            || !config::get(|c| c.color_transition && !c.focus_mode)
            || dock_edge() != Edge::Bottom;
        s.set(if at_once {
            Sweep {
                base: color.clone(),
                next: color,
                n,
            }
        } else {
            // A wipe still running settles first, so the new one starts over the colour now on screen.
            Sweep {
                base: now.next,
                next: color,
                n,
            }
        });
    });
}

/// The same colour fully transparent, so the gradient fades out without darkening.
fn transparent(color: &str) -> String {
    let lower = color.trim().to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|rest| rest.split(')').next());
    match inner.map(|i| i.split(',').take(3).map(str::trim).collect::<Vec<_>>()) {
        Some(c) if c.len() == 3 => format!("rgba({},{},{},0)", c[0], c[1], c[2]),
        _ => "rgba(0,0,0,0)".into(),
    }
}

/// The new colour as a gradient: solid at the top, fading out over SWEEP_FEATHER at its lower edge.
/// The whole band slides down from above the strip, so its soft edge leads the change.
fn sweep(height: f32) -> Option<El> {
    let s = SWEEP.with(|s| s.get().clone());
    let next = s.next?;
    if s.base.as_ref() == Some(&next) {
        return None;
    }
    let total = height + SWEEP_FEATHER;
    let solid = crate::util::js_round((height / total * 100.0) as f64);
    let gradient = format!(
        "linear-gradient(to bottom, {next} 0%, {next} {solid}%, {} 100%)",
        transparent(&next)
    );
    Some(
        view()
            .key(format!("sweep-{}", s.n))
            .motion_from(MotionValues::new().top(-total))
            .on_transition_end(|property| {
                if property == Prop::Top {
                    SWEEP.with(|s| s.update(|s| s.base = s.next.clone()));
                }
            })
            .s(move |st| {
                st.absolute()
                    .top(0)
                    .left(0)
                    .right(0)
                    .h(total)
                    .bg_css(gradient.as_str())
                    .transition(Prop::Top, SWEEP_MS, Easing::EaseInOut)
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_keeps_the_colour() {
        assert_eq!(transparent("rgb(200,60,40)"), "rgba(200,60,40,0)");
        assert_eq!(transparent("rgba(1, 2, 3, 0.5)"), "rgba(1,2,3,0)");
        assert_eq!(transparent("#fff"), "rgba(0,0,0,0)");
    }
}
