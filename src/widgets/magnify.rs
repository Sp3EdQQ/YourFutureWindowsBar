//! Port of `src/widgets/magnify.ts`: the macOS Dock magnification ("macos" hover effect) and the
//! room of the Start + Apps group. The icons near the pointer grow along a bell curve; everything
//! is computed from the pointer's position in the row's unmagnified layout, so the layout is a
//! pure function of where the pointer is and never chases itself.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::config::{self, DockMode, HoverEffect, WidgetInstance};
use crate::native::shell_events::{ShellEvent, on_shell_event, watch_pointer_leave};
use crate::native::win32::{cursor_pos, key, top_window_at};
use crate::services::taskbar_prefs::{self, Edge, dock_edge, dock_vertical};
use crate::theme::{COMPACT_PAD, ui};
use crate::ui::{El, Length, Prop, Style};
use crate::util::Unsub;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    Dock,
    Preview,
}

#[derive(Default)]
struct Rows {
    /// Pointer position over each row, in unmagnified px from its first slot; None while outside.
    pointer: HashMap<RowId, f32>,
    /// What the row shows: the pointer and the effect's strength, eased toward the real ones.
    shown: HashMap<RowId, Shown>,
    widths: HashMap<RowId, f32>,
    watchers: HashMap<RowId, (Unsub, Unsub)>,
    extra_cache: HashMap<(usize, u32, u32), f32>,
    app_counts: HashMap<String, usize>,
    app_wanted: HashMap<String, usize>,
}

thread_local! {
    static ROWS: RefCell<Rows> = RefCell::new(Rows::default());
}

/// A row's magnification as drawn, as the Windhawk dock mod (Taskbar Dock Animation) does it: a
/// pointer move only stores where the pointer is, and once per frame the drawn pointer follows it
/// by exponential smoothing (the same at any frame rate) while the strength ramps in or out over
/// the hover speed. Restarting an eased transition on every move of a fast mouse made the icons
/// stutter.
#[derive(Clone, Copy, Debug)]
struct Shown {
    u: f32,
    /// 0 (no effect) to 1 (full), linear; drawn through smoothstep.
    strength: f32,
    at: Instant,
}

/// Advances the row's drawn state to now; None while it shows no magnification. Asks for another
/// frame until it has caught up with the pointer.
fn advance(id: RowId) -> Option<(f32, f32)> {
    let ms = speed();
    let now = Instant::now();
    let (shown, settled) = ROWS.with(|r| {
        let mut r = r.borrow_mut();
        let target = r.pointer.get(&id).copied();
        let mut s = match (r.shown.get(&id).copied(), target) {
            (Some(s), _) => s,
            (None, Some(u)) => Shown {
                u,
                strength: 0.0,
                at: now,
            },
            (None, None) => return (None, true),
        };
        let dt = now.saturating_duration_since(s.at).as_secs_f32().min(0.1);
        s.at = now;
        if let Some(t) = target {
            // A time constant of a quarter of the hover speed: 20 ms at 80 ms, 42 at 170.
            let tau = (ms / 4.0).clamp(8.0, 60.0) / 1000.0;
            let alpha = if ms <= 0.0 { 1.0 } else { 1.0 - (-dt / tau).exp() };
            s.u += (t - s.u) * alpha;
            if (t - s.u).abs() < 0.05 {
                s.u = t;
            }
        }
        let goal = if target.is_some() { 1.0 } else { 0.0 };
        let step = if ms <= 0.0 { 1.0 } else { dt * 1000.0 / ms };
        s.strength = if s.strength < goal {
            (s.strength + step).min(goal)
        } else {
            (s.strength - step).max(goal)
        };
        if target.is_none() && s.strength <= 0.0 {
            r.shown.remove(&id);
            return (None, true);
        }
        r.shown.insert(id, s);
        let settled = s.strength == goal && target.is_none_or(|t| t == s.u);
        let k = s.strength * s.strength * (3.0 - 2.0 * s.strength);
        (Some((s.u, k)), settled)
    });
    if !settled {
        crate::ui::window::request_animation_frame();
    }
    shown
}

/// Room for the Start + Apps group: app icons that do not fit go behind a "•••" button.
#[derive(Clone, Debug, PartialEq)]
pub struct DockRoom {
    /// Logical length of the dock's edge of its monitor (0 until known).
    pub screen: f32,
    /// Measured widths of the widgets outside the group.
    pub widths: HashMap<String, f32>,
    /// App slots the group has room for.
    pub app_slots: usize,
}

thread_local! {
    pub static DOCK_ROOM: RefCell<DockRoom> = RefCell::new(DockRoom { screen: 0.0, widths: HashMap::new(), app_slots: usize::MAX });
}

pub fn dock_room() -> DockRoom {
    DOCK_ROOM.with(|r| r.borrow().clone())
}

pub fn set_dock_room_screen(width: f32) {
    let changed = DOCK_ROOM.with(|r| {
        let mut r = r.borrow_mut();
        if (r.screen - width).abs() > 0.5 {
            r.screen = width;
            true
        } else {
            false
        }
    });
    if changed {
        crate::ui::window::invalidate_all();
    }
}

pub fn set_app_slots(slots: usize) {
    let changed = DOCK_ROOM.with(|r| std::mem::replace(&mut r.borrow_mut().app_slots, slots) != slots);
    if changed {
        crate::ui::window::invalidate_all();
    }
}

fn release(id: RowId) {
    let (watch, had) = ROWS.with(|r| {
        let mut r = r.borrow_mut();
        (r.watchers.remove(&id), r.pointer.remove(&id).is_some())
    });
    if let Some((a, b)) = watch {
        a();
        b();
    }
    if had {
        crate::ui::window::invalidate_all();
    }
}

/// A pointer that leaves the window fast may not deliver the row's hover-out, which would leave
/// the icons magnified: while a row is magnified, the cursor is followed (EVENT_OBJECT_LOCATIONCHANGE)
/// and the row lets go once it is over another window.
fn watch(id: RowId) {
    if ROWS.with(|r| r.borrow().watchers.contains_key(&id)) {
        return;
    }
    let (x, y) = cursor_pos();
    let Some(owner) = top_window_at(x, y).map(key) else {
        return;
    };
    let stop = watch_pointer_leave(owner);
    let off = on_shell_event(move |e| {
        if *e == (ShellEvent::PointerLeft { owner }) {
            release(id);
        }
    });
    ROWS.with(|r| r.borrow_mut().watchers.insert(id, (off, stop)));
}

/// Geometry of one magnifying row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Base slot width (all slots equal, no gap).
    pub slot: f32,
    pub icon: f32,
    /// Height of the slot the icon is centred in.
    pub height: f32,
    /// Room above the slot the icon may grow into before the window clips it.
    pub headroom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub count: usize,
    pub slot: f32,
    /// Padding before the first slot, inside the measured box.
    pub inset: f32,
    /// 0 keeps its left edge, 0.5 grows on both sides, 1 keeps its right edge.
    pub anchor: f32,
}

pub fn magnifying() -> bool {
    crate::widgets::ui::hover_effect() == HoverEffect::Macos
}

/// The dock row runs down a column on a side edge: the effect works along y.
fn column_row(id: RowId) -> bool {
    id == RowId::Dock && dock_vertical()
}

/// Radius of the bell, in slots: like the Dock, about three icons each side react.
const RANGE: f32 = 3.0;

fn speed() -> f32 {
    config::get(|c| c.hover_speed).clamp(0.0, 600.0) as f32
}

/// Peak scale: from the intensity slider, but never taller than the window can show.
fn max_scale(m: &Metrics) -> f32 {
    let k = (config::get(|c| c.hover_intensity) / 100.0).clamp(0.25, 2.0) as f32;
    let wanted = 1.0 + 0.6 * k;
    // The icon grows up from its bottom edge; 2 px spare against rounding on scaled screens.
    let cap = ((m.height + m.icon) / 2.0 + m.headroom - 2.0) / m.icon;
    wanted.min(cap).max(1.0)
}

/// Icon size at the peak of the bell, in px.
pub fn peak_size(m: &Metrics) -> f32 {
    (m.icon * max_scale(m)).ceil()
}

/// Puts the row's pointer tracking on `el` (onSize, onPointerMove, onHover).
pub fn magnify_row(el: El, id: RowId, row: Rc<dyn Fn() -> Row>, on_resize: Option<Rc<dyn Fn()>>) -> El {
    let r2 = row.clone();
    el.on_size(move |w, h| {
        ROWS.with(|r| r.borrow_mut().widths.insert(id, if column_row(id) { h } else { w }));
        if let Some(f) = &on_resize {
            f();
        }
    })
    .on_pointer_move(move |p| {
        let x = if column_row(id) { p.local_y } else { p.local_x };
        let r = r2();
        let base = r.count as f32 * r.slot;
        // What the magnification added to the row; with a centred row half of it lies left of the
        // first slot, so the unmagnified position stays where it is on screen.
        let width = ROWS
            .with(|rows| rows.borrow().widths.get(&id).copied())
            .unwrap_or(base + 2.0 * r.inset);
        let extra = (width - 2.0 * r.inset - base).max(0.0);
        let u = (x - r.inset - r.anchor * extra).clamp(-r.slot, base + r.slot);
        ROWS.with(|rows| rows.borrow_mut().pointer.insert(id, u));
        // Only the row's own window changes. It renders on the next loop turn, not at the next
        // vsync: the frame clock waits on DwmFlush, which on a still screen (only the cursor
        // moving) may not come until something else draws, and the hover then lagged behind.
        // A fast mouse still makes one render at a time: Present holds at most one frame.
        crate::ui::window::invalidate_event_window();
        watch(id);
    })
    .on_hover(move |inside| {
        if !inside {
            release(id);
        }
    })
}

/// The bell: scale of slot `index` with the pointer at unmagnified position `u`.
fn bell(u: f32, index: usize, m: &Metrics, peak: f32) -> f32 {
    let d = (u - (index as f32 + 0.5) * m.slot).abs();
    let range = RANGE * m.slot;
    if d >= range {
        return 1.0;
    }
    1.0 + (peak - 1.0) * ((1.0 + (std::f32::consts::PI * d / range).cos()) / 2.0)
}

/// `--dock-bench`: puts the row's pointer at `u` (None: outside), as a pointer move would.
pub fn bench_pointer(id: RowId, u: Option<f32>) {
    ROWS.with(|r| match u {
        Some(u) => {
            r.borrow_mut().pointer.insert(id, u);
        }
        None => {
            r.borrow_mut().pointer.remove(&id);
        }
    });
}

/// Scale of the icon in slot `index` for the current pointer.
pub fn magnify_scale(id: RowId, index: usize, m: &Metrics) -> f32 {
    if !magnifying() {
        return 1.0;
    }
    let Some((u, strength)) = advance(id) else {
        return 1.0;
    };
    1.0 + (bell(u, index, m, max_scale(m)) - 1.0) * strength
}

/// The most width `count` slots can gain, wherever the pointer is.
pub fn max_extra(count: usize, m: &Metrics) -> f32 {
    if !magnifying() || count == 0 {
        return 0.0;
    }
    let peak = max_scale(m);
    let k = (count, m.slot.to_bits(), peak.to_bits());
    if let Some(v) = ROWS.with(|r| r.borrow().extra_cache.get(&k).copied()) {
        return v;
    }
    let mut most = 0.0f32;
    let mut u = 0.0;
    while u <= count as f32 * m.slot {
        let extra: f32 = (0..count).map(|i| m.slot * (bell(u, i, m, peak) - 1.0)).sum();
        most = most.max(extra);
        u += m.slot / 8.0;
    }
    let v = most.ceil();
    ROWS.with(|r| {
        let mut r = r.borrow_mut();
        if r.extra_cache.len() > 64 {
            r.extra_cache.clear();
        }
        r.extra_cache.insert(k, v);
    });
    v
}

/// Width the magnification adds to a row right now (as laid out, transitions included).
pub fn current_extra(id: RowId, count: usize, slot: f32, inset: f32) -> f32 {
    ROWS.with(|r| r.borrow().widths.get(&id).copied())
        .map_or(0.0, |w| (w - 2.0 * inset - count as f32 * slot).max(0.0))
}

/// Styles of one magnified icon: sizes go through layout, not transform.
pub struct Magnified {
    /// On the slot: its width grows with the icon, pushing the neighbours aside.
    pub slot: Style,
    /// An absolute box in the slot holding the icon: bottom edge fixed, grows upward, centred.
    pub boxed: Style,
    /// On the icon: its animated width and height.
    pub icon: Style,
    pub size: f32,
    /// Half the width the slot gained.
    pub grow: f32,
    /// A slot-sized absolute box that follows the icon's top-right corner, for the badge.
    pub corner: Style,
}

/// Styles for the icon in slot `index`, magnified for the current pointer.
pub fn magnify_styles(id: RowId, index: usize, m: &Metrics) -> Magnified {
    let s = magnify_scale(id, index, m);
    // The sizes are eased frame by frame (`advance`): no transitions on top of them.
    let t = |s: Style, _: Prop| s;
    let size = (m.icon * s * 10.0).round() / 10.0;
    let grow = m.slot * (s - 1.0) / 2.0;
    let rise = size - m.icon;
    if column_row(id) {
        let right = dock_edge() == Edge::Right;
        let outer = (m.height - m.icon) / 2.0;
        let along = (m.slot * s * 10.0).round() / 10.0;
        let boxed = Style::new()
            .absolute()
            .top(0)
            .bottom(0)
            .w(size)
            .justify(crate::ui::Justify::Center);
        let boxed = if right { boxed.right(outer) } else { boxed.left(outer) };
        return Magnified {
            slot: t(Style::new().h(along), Prop::Height),
            boxed: t(boxed, Prop::Width),
            icon: t(t(Style::new().w(size).h(size), Prop::Width), Prop::Height),
            size,
            grow,
            corner: t(
                t(
                    Style::new()
                        .absolute()
                        .top((along - size) / 2.0 - (m.slot - m.icon) / 2.0)
                        .left(if right { 0.0 } else { rise })
                        .w(m.height)
                        .h(m.slot),
                    Prop::Top,
                ),
                Prop::Left,
            ),
        };
    }
    Magnified {
        slot: t(Style::new().w((m.slot * s * 10.0).round() / 10.0), Prop::Width),
        boxed: t(
            Style::new()
                .absolute()
                .left(0)
                .right(0)
                .bottom((m.height - m.icon) / 2.0)
                .h(size)
                .align(crate::ui::Align::Center),
            Prop::Height,
        ),
        icon: t(t(Style::new().w(size).h(size), Prop::Width), Prop::Height),
        size,
        grow,
        corner: t(
            t(
                Style::new()
                    .absolute()
                    .top(-rise)
                    .left(grow + rise / 2.0)
                    .w(m.slot)
                    .h(m.height),
                Prop::Top,
            ),
            Prop::Left,
        ),
    }
}

// ---------------------------------------------------------------- the Start + Apps group

pub fn set_app_count(instance_id: &str, count: usize) {
    ROWS.with(|r| r.borrow_mut().app_counts.insert(instance_id.to_string(), count));
}

fn group_core(kind: &str) -> bool {
    kind == "start" || kind == "apps"
}

/// Search box sizes, in app slots, so the group's slots stay equal for the magnification.
pub const SEARCH_TYPE: &str = "launcher-search";

/// The look a search widget draws: "system" follows Windows' taskbar Search setting.
pub fn search_look(look: &str) -> &'static str {
    if look != "system" {
        return match look {
            "hidden" => "hidden",
            "icon" => "icon",
            "label" => "label",
            "wide" => "wide",
            _ => "normal",
        };
    }
    ["hidden", "icon", "normal", "label"][taskbar_prefs::with(|p| p.search).min(3) as usize]
}

pub fn search_slots(look: &str) -> usize {
    match search_look(look) {
        "hidden" => 0,
        "icon" => 1,
        "label" => 2,
        "wide" => 5,
        _ => 4,
    }
}

/// Whether a widget sits in the Start + Apps group. Search joins it when placed right next to
/// Start or Apps, as the taskbar's Search sits between Start and the app buttons.
pub fn in_dock_group(id: &str, list: &[WidgetInstance]) -> bool {
    let Some(i) = list.iter().position(|w| w.id == id) else {
        return false;
    };
    let w = &list[i];
    if group_core(&w.kind) {
        return true;
    }
    if w.kind != SEARCH_TYPE {
        return false;
    }
    let near = |j: Option<usize>| j.and_then(|j| list.get(j)).is_some_and(|w| group_core(&w.kind));
    near(i.checked_sub(1)) || near(Some(i + 1))
}

pub fn in_group(id: &str) -> bool {
    config::get(|c| in_dock_group(id, &c.widgets))
}

fn slots_of(w: &WidgetInstance, list: &[WidgetInstance]) -> usize {
    match w.kind.as_str() {
        "start" => 1,
        "apps" => ROWS.with(|r| r.borrow().app_counts.get(&w.id).copied().unwrap_or(0)),
        SEARCH_TYPE if in_dock_group(&w.id, list) => {
            search_slots(w.config.get("width").and_then(|v| v.as_str()).unwrap_or("system"))
        }
        _ => 0,
    }
}

pub fn note_slot_width(id: &str, width: f32) {
    let changed = DOCK_ROOM.with(|r| {
        let mut r = r.borrow_mut();
        if (r.widths.get(id).copied().unwrap_or(-1.0) - width).abs() > 0.5 {
            r.widths.insert(id.to_string(), width);
            true
        } else {
            false
        }
    });
    if changed {
        crate::ui::window::invalidate_all();
    }
}

/// Slots the group spends on Start and Search (everything but app icons).
pub fn fixed_group_slots() -> usize {
    config::get(|c| {
        c.widgets
            .iter()
            .filter(|w| w.kind != "apps")
            .map(|w| slots_of(w, &c.widgets))
            .sum()
    })
}

/// How many icon slots apps widget `id` may use when it has `wanted` icons.
pub fn app_room(id: &str, wanted: usize) -> usize {
    ROWS.with(|r| r.borrow_mut().app_wanted.insert(id.to_string(), wanted));
    let mut left = dock_room().app_slots as i64;
    let widgets = config::get(|c| {
        c.widgets
            .iter()
            .map(|w| (w.id.clone(), w.kind.clone()))
            .collect::<Vec<_>>()
    });
    for (wid, kind) in widgets {
        if kind != "apps" {
            continue;
        }
        if wid == id {
            break;
        }
        left -= ROWS.with(|r| r.borrow().app_wanted.get(&wid).copied().unwrap_or(0)) as i64;
    }
    left.max(1) as usize
}

/// Index of `local` (an icon of widget `instance_id`) across the whole group.
pub fn dock_index(instance_id: &str, local: usize) -> usize {
    config::get(|c| {
        let mut index = 0;
        for w in &c.widgets {
            if w.id == instance_id {
                return index + local;
            }
            index += slots_of(w, &c.widgets);
        }
        index + local
    })
}

/// The dock's slots: the icon may grow over the dock padding and, in the strip, its margin.
pub fn dock_metrics() -> Metrics {
    let strip = config::get(|c| {
        if c.reserves_space() && c.mode != DockMode::Full {
            c.bottom_margin
        } else {
            0.0
        }
    }) as f32;
    let pad = if dock_vertical() {
        COMPACT_PAD
    } else {
        ui::dock::PADDING
    } as f32;
    Metrics {
        slot: ui::app::slot() as f32,
        icon: ui::app::icon() as f32,
        height: ui::tile::height() as f32,
        headroom: pad + strip,
    }
}

pub fn dock_count() -> usize {
    config::get(|c| c.widgets.iter().map(|w| slots_of(w, &c.widgets)).sum())
}

/// A pixel size from a magnified style's width (tests).
pub fn style_width(s: &Style) -> Option<f32> {
    match s.width {
        Some(Length::Px(v)) => Some(v),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bell_peaks_under_the_pointer_and_fades_out() {
        let m = Metrics {
            slot: 44.0,
            icon: 32.0,
            height: 52.0,
            headroom: 6.0,
        };
        let peak = 1.6;
        assert!((bell(22.0, 0, &m, peak) - 1.6).abs() < 1e-4);
        assert_eq!(bell(22.0, 5, &m, peak), 1.0);
        assert!(bell(22.0, 1, &m, peak) > 1.0);
    }

    #[test]
    fn group_membership() {
        let w = |id: &str, kind: &str| WidgetInstance {
            id: id.into(),
            kind: kind.into(),
            config: Default::default(),
            place: Default::default(),
        };
        let list = vec![
            w("a", "clock"),
            w("s", "start"),
            w("q", SEARCH_TYPE),
            w("p", "apps"),
            w("z", SEARCH_TYPE),
        ];
        assert!(!in_dock_group("a", &list));
        assert!(in_dock_group("s", &list) && in_dock_group("q", &list) && in_dock_group("p", &list));
        assert!(in_dock_group("z", &list));
        assert!(!in_dock_group("missing", &list));
    }
}
