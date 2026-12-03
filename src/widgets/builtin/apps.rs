//! Port of `src/widgets/builtin/apps.tsx`: the Windows taskbar's pinned apps, the dock's own pins and
//! the open apps, as taskbar buttons (combined icons, or a labelled button per window when Windows
//! is set not to combine), with the overflow button, Shift/Ctrl/middle clicks, the app menu and
//! the window previews (menu/window_preview.rs).
//! Badges and progress come from services/badges.rs and taskbar_host.rs, and for apps started
//! before the dock from Explorer's own buttons (services/explorer_buttons.rs).
//! The app menu carries the app's jump list (native/jump_list.rs).
//! Buttons drag sideways into the dock's own order; files dragged onto a button bring its window
//! forward (or open its previews) and dropped there open with the app.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::app_groups::{self, AppGroup, Slot};
use crate::config;
use crate::menu::{Menu, MenuItem, click_app, glyph, hide_preview, hover_app, show_dock_menu, update_dock_menu};
use crate::native::jump_list::{
    JumpCategory, JumpKind, app_id_for_shortcut, app_id_for_window, default_app_id_for_program, link_icon_pixels,
    read_jump_list,
};
use crate::native::win32::{cursor_pos, key_held};
use crate::rt::{self, TimerId};
use crate::services::badges::{acquire_badges, badge_for};
use crate::services::icons::icon_for;
use crate::services::taskbar_host::{ButtonProgress, progress_for};
use crate::services::taskbar_pins::{TaskbarPin, taskbar_pins, unpin_from_taskbar, watch_taskbar_pins};
use crate::services::taskbar_prefs::{self, dock_vertical};
use crate::services::windows::{
    AppWindow, Desktop, activate_app, activate_window_button, close_app, cycle_app, desktop, end_task, focus_window,
    launch, launch_as_admin, minimize_app, open_file_location, pretty_name, restore_app, show_window_system_menu,
    windows_poller,
};
use crate::theme::{device_px, ui};
use crate::ui::store::Store;
use crate::ui::{
    Align, Animation, Easing, El, Fit, Justify, Prop, StateStyle, Style, Transform, column, image, label, pressable,
    row, view,
};
use crate::widgets::magnify::{
    RowId, app_room, dock_index, dock_metrics, magnify_styles, magnifying, peak_size, set_app_count,
};
use crate::widgets::ui::{axis_box, hit_reach, icon_hover, windows_highlight, windows_hover_plate};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MBUTTON: u16 = 0x04;

/// Reordering by dragging a button sideways, as on the taskbar. Windows keeps the order of its
/// pins in Explorer's memory and writes Taskband\Favorites itself; IPinnedList3 has no move, and
/// its Modify silently ignores pins from other processes on Windows 11, so the order cannot be
/// written to the Windows taskbar from here. The dock keeps its own order instead, in the widget's
/// `order` (pins, dock pins and open apps alike); buttons it does not know keep Windows' place.
#[derive(Clone, Debug, Default, PartialEq)]
struct AppDrag {
    instance: String,
    source: String,
    over: String,
    /// The button the drag has rested on long enough: dropped there, the two form a group.
    group: String,
}

thread_local! {
    static APP_DRAG: Store<AppDrag> = Store::default();
    /// Files resting on a button: the timer that brings its window forward.
    static DRAG_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    /// Apps the dock just started, by key: their icon bounces (the number keys each bounce).
    static BOUNCE: Store<HashMap<String, u64>> = Store::default();
    static BOUNCES: Cell<u64> = const { Cell::new(0) };
    /// A drag resting on a button: the timer that turns the drop into grouping.
    static GROUP_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    /// Scroll mode (config `overflow`): the first button shown, per apps widget.
    static SCROLL: Store<HashMap<String, usize>> = Store::default();
    /// A middle-button drag scrolling the row: where it started along the dock, and the first
    /// button shown then.
    static PAN: Cell<Option<(f32, usize)>> = const { Cell::new(None) };
    /// The middle button scrolled the row: the click it ends with starts nothing.
    static PANNED: Cell<bool> = const { Cell::new(false) };
}

/// Scroll mode: the first button shown in widget `instance`'s row (clamped where it is drawn).
fn scroll_offset(instance: &str) -> usize {
    SCROLL.with(|s| s.get().get(instance).copied().unwrap_or(0))
}

fn set_scroll(instance: &str, first: usize) {
    if scroll_offset(instance) != first {
        SCROLL.with(|s| s.update(|m| m.insert(instance.to_string(), first)));
    }
}

/// Scroll mode: of buttons `widths` wide (in slots) in a row with `room` slots, the first shown
/// (`offset`, never past where the last ones fill the row), how many fit from there, and the
/// furthest first button.
pub fn scroll_window(widths: &[usize], room: usize, offset: usize) -> (usize, usize, usize) {
    let mut last_start = widths.len();
    let mut used = 0;
    while last_start > 0 && used + widths[last_start - 1] <= room {
        last_start -= 1;
        used += widths[last_start];
    }
    let start = offset.min(last_start);
    let mut shown = 0;
    let mut used = 0;
    for &w in &widths[start..] {
        if used + w > room && shown > 0 {
            break;
        }
        used += w;
        shown += 1;
    }
    (start, shown, last_start)
}

/// A middle-button drag along the row scrolls it, a slot per slot moved; `pos` is the pointer
/// along the dock, `last` the furthest first button.
fn pan(instance: &str, pos: f32, last: usize) {
    if !key_held(VK_MBUTTON) {
        PAN.with(|p| p.set(None));
        return;
    }
    let Some((from, first)) = PAN.with(Cell::get) else {
        PAN.with(|p| p.set(Some((pos, scroll_offset(instance)))));
        return;
    };
    let moved = ((from - pos) / ui::app::slot() as f32).round() as i64;
    let next = (first as i64 + moved).clamp(0, last as i64) as usize;
    if next != scroll_offset(instance) {
        set_scroll(instance, next);
        PANNED.with(|p| p.set(true));
    }
}

/// Whether a middle click ends a middle-button scroll (and so starts nothing); clears it.
fn take_panned() -> bool {
    PAN.with(|p| p.set(None));
    PANNED.with(|p| p.replace(false))
}

/// How long a dragged button rests on another before a drop groups them (a quicker drop reorders).
const GROUP_DWELL_MS: u64 = 600;

/// One launch bounce, as opentaskbar's: up 12 px and back in 240 ms, then 5 px and back by 420.
const BOUNCE_MS: u64 = 420;

/// The icon of an app the dock starts bounces once, away from the screen edge.
fn bounce(key: &str) {
    if !config::get(|c| c.launch_bounce) {
        return;
    }
    let n = BOUNCES.with(|b| {
        b.set(b.get() + 1);
        b.get()
    });
    BOUNCE.with(|s| s.update(|m| m.insert(key.to_string(), n)));
    let key = key.to_string();
    rt::set_timeout(BOUNCE_MS + 40, move || {
        BOUNCE.with(|s| {
            if s.get().get(&key) == Some(&n) {
                s.update(|m| m.remove(&key));
            }
        })
    });
}

/// `el` bouncing while its app starts: two hops, each up and back (alternate), the second later
/// and lower; the two translations add up.
fn bounce_wrap(key: &str, el: El) -> El {
    let Some(n) = BOUNCE.with(|s| s.get().get(key).copied()) else {
        return el;
    };
    let (dx, dy) = match taskbar_prefs::dock_edge() {
        taskbar_prefs::Edge::Bottom => (0.0, -1.0),
        taskbar_prefs::Edge::Top => (0.0, 1.0),
        taskbar_prefs::Edge::Left => (1.0, 0.0),
        taskbar_prefs::Edge::Right => (-1.0, 0.0),
    };
    let hop = |height: f32, ms: f32, delay: f32| {
        Animation::new(StateStyle::new().transform(Transform::IDENTITY), ms)
            .to(StateStyle::new().transform(Transform::translate(dx * height, dy * height)))
            .iterations(2.0)
            .alternate()
            .easing(Easing::EaseOut)
            .delay(delay)
    };
    view()
        .key(format!("bounce-{n}"))
        .s(|s| s.animation(Some(hop(12.0, 120.0, 0.0))))
        .child(view().s(|s| s.animation(Some(hop(5.0, 90.0, 240.0)))).child(el))
}

fn app_drag() -> AppDrag {
    APP_DRAG.with(|s| s.get().clone())
}

fn set_app_drag(f: impl FnOnce(&mut AppDrag)) {
    APP_DRAG.with(|s| s.update_if_changed(f));
}

/// Moves the button keyed `source` to where `target` is.
type MoveFn = Rc<dyn Fn(&str, &str)>;

/// Whether the pointer is over the dock's window.
fn pointer_on_dock() -> bool {
    let Some(hwnd) = crate::native::dock_window::DockWindow::handle() else {
        return false;
    };
    let r = crate::native::win32::window_rect(hwnd);
    let (x, y) = cursor_pos();
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// The drag props of one button (and its hit reach): drag it sideways, drop another on it. A
/// drag resting on a button for GROUP_DWELL_MS makes the drop group the two (`on_group`).
fn app_drag_props(el: El, instance: &str, key: &str, on_move: MoveFn, on_group: MoveFn) -> El {
    let (i1, i2, i3, i4) = (
        instance.to_string(),
        instance.to_string(),
        instance.to_string(),
        instance.to_string(),
    );
    let (k1, k2, k3) = (key.to_string(), key.to_string(), key.to_string());
    let m2 = on_move.clone();
    let g2 = on_group.clone();
    el.draggable()
        .drop_target()
        .on_drag_start(move |_| {
            hide_preview(true);
            DRAG_TIMER.with(rt::clear_slot);
            GROUP_TIMER.with(rt::clear_slot);
            set_app_drag(|d| {
                d.instance = i1.clone();
                d.source = k1.clone();
            });
        })
        .on_drag_enter(move |_| {
            let d = app_drag();
            // Still the same button (its body and its hit reach both enter): the rest goes on.
            if d.source.is_empty() || d.instance != i2 || d.over == k2 {
                return;
            }
            GROUP_TIMER.with(rt::clear_slot);
            set_app_drag(|d| {
                d.over = k2.clone();
                d.group.clear();
            });
            if d.source == k2 {
                return;
            }
            let key = k2.clone();
            let t = rt::set_timeout(GROUP_DWELL_MS, move || {
                GROUP_TIMER.with(|t| t.set(None));
                set_app_drag(|d| {
                    if !d.source.is_empty() && d.over == key {
                        d.group = key.clone();
                    }
                });
            });
            GROUP_TIMER.with(|g| g.set(Some(t)));
        })
        // Leaving a button keeps it as the target: past the last (or first) one the dragged
        // button stays at that end, as on the taskbar; entering another button retargets it.
        .on_drop(move |_| {
            GROUP_TIMER.with(rt::clear_slot);
            let d = app_drag();
            let source = if d.instance == i3 { d.source } else { String::new() };
            let grouped = d.group == k3;
            // Cleared first: the new order renders with no slide left to ease back.
            set_app_drag(|d| *d = AppDrag::default());
            if !source.is_empty() {
                if grouped {
                    on_group(&source, &k3);
                } else {
                    on_move(&source, &k3);
                }
            }
        })
        .on_drag_end(move |_| {
            GROUP_TIMER.with(rt::clear_slot);
            // Not dropped on a button (released past the end of the group): it lands where it was
            // shown, if still on the bar; released off the bar, it goes back, as on the taskbar.
            let d = app_drag();
            let source = if d.instance == i4 { d.source } else { String::new() };
            let (over, group) = (d.over, d.group);
            set_app_drag(|d| *d = AppDrag::default());
            if source.is_empty() || !pointer_on_dock() {
                return;
            }
            if !group.is_empty() && source != group {
                g2(&source, &group);
            } else if !over.is_empty() && source != over {
                m2(&source, &over);
            }
        })
}

/// How far each visible button's look slides while one is dragged, in px along the bar: the
/// dragged one moves to where it will land and the ones it passes make room, as the taskbar's
/// icons do. The slots themselves stay put, so the button under the pointer is where it lands.
fn app_shifts(instance: &str, keys: &[String], slots: &[usize]) -> Vec<f32> {
    let mut shifts = vec![0.0; keys.len()];
    let d = app_drag();
    // Resting on a button to group: the row stays as it is.
    if d.instance != instance || d.source.is_empty() || d.over.is_empty() || d.source == d.over || !d.group.is_empty() {
        return shifts;
    }
    let source: Vec<usize> = (0..keys.len()).filter(|&i| keys[i] == d.source).collect();
    let target: Vec<usize> = (0..keys.len()).filter(|&i| keys[i] == d.over).collect();
    let (Some(&s0), Some(&s1), Some(&t0), Some(&t1)) = (source.first(), source.last(), target.first(), target.last())
    else {
        return shifts;
    };
    let px = |i: usize| slots[i] as f32 * ui::app::slot() as f32;
    let width: f32 = source.iter().map(|&i| px(i)).sum();
    let mut passed = 0.0;
    if s0 < t0 {
        // Moving forward: it lands after the target; the buttons in between step back.
        for (i, shift) in shifts.iter_mut().enumerate().take(t1 + 1).skip(s1 + 1) {
            *shift = -width;
            passed += px(i);
        }
        for &i in &source {
            shifts[i] = passed;
        }
    } else {
        for (i, shift) in shifts.iter_mut().enumerate().take(s0).skip(t0) {
            *shift = width;
            passed += px(i);
        }
        for &i in &source {
            shifts[i] = -passed;
        }
    }
    shifts
}

/// A button's look, slid by `shift` px along the bar; it eases only while a drag is going on, so
/// the drop lands without a jump.
fn shift_style(shift: f32) -> Style {
    let s = Style::new()
        .absolute()
        .left(0)
        .top(0)
        .right(0)
        .bottom(0)
        .transform(if dock_vertical() {
            Transform::translate(0.0, shift)
        } else {
            Transform::translate(shift, 0.0)
        });
    if app_drag().source.is_empty() {
        s
    } else {
        s.transition(Prop::Transform, 200.0, Easing::EaseOut)
    }
}

/// Files dragged over a button, as on the taskbar: once they rest there for the system hover
/// time, the app's most recent window comes forward so the files can be dropped into it; an app
/// with several windows opens its thumbnails instead, and the files go on to one of them. Never
/// minimizes, unlike a click.
fn drag_hover_app(key: &str, hovered: bool) {
    DRAG_TIMER.with(rt::clear_slot);
    if !hovered {
        crate::menu::window_preview::drag_over_app(key, false);
        return;
    }
    let key = key.to_string();
    let t = rt::set_timeout(crate::native::win32::mouse_hover_time() as u64, move || {
        DRAG_TIMER.with(|t| t.set(None));
        let d = desktop();
        let Some(app) = d.apps.iter().find(|a| a.key == key) else {
            return;
        };
        if app.windows.is_empty() {
            return;
        }
        if app.windows.len() > 1 {
            crate::menu::window_preview::drag_over_app(&key, true);
            return;
        }
        let minimized: Vec<isize> = app.windows.iter().filter(|w| w.minimized).map(|w| w.hwnd).collect();
        let target = app
            .recent
            .iter()
            .find(|h| !minimized.contains(h))
            .or(app.recent.first())
            .copied();
        if let Some(h) = target {
            focus_window(h);
        }
    });
    DRAG_TIMER.with(|d| d.set(Some(t)));
}

/// Files dropped on a button open with that app: the shell drop handler of its pin, .lnk or program.
fn drop_on_app(item: &Item, paths: Vec<String>) {
    DRAG_TIMER.with(rt::clear_slot);
    crate::menu::window_preview::drag_over_app(&item.key, false);
    let launch_path = item.launch.clone();
    // After the engine's own Drop has returned to the drag source (Explorer).
    rt::set_timeout(0, move || {
        if !crate::native::drop_target::drop_files_on(&launch_path, &paths, cursor_pos()) {
            elog!("[apps] the app did not take the files: {launch_path}");
        }
    });
}

/// An app pinned to the dock only; it keeps its identity so its windows group under it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct DockPin {
    /// What starts it: the program, or shell:AppsFolder\<AUMID> for packaged apps.
    path: String,
    /// The running app's key (its AppUserModelID key, or the lower-cased program).
    key: String,
    /// Lower-cased program, for windows that set no AppUserModelID.
    program: String,
    name: String,
}

#[derive(Clone, Debug)]
struct Item {
    key: String,
    /// Its place in the dock's own order (`order` in the widget's config): the pin's key, else the app's.
    order_key: String,
    exe: String,
    /// What a click starts when the app is not running: the pinned shortcut, as the taskbar does.
    launch: String,
    /// The Windows taskbar pin it comes from.
    pin: Option<TaskbarPin>,
    /// Pinned to the dock only (Windows does not let other programs pin to its taskbar).
    dock_pin: Option<DockPin>,
    name: String,
    running: bool,
    active: bool,
    windows: usize,
    /// One of its windows asked for attention (FlashWindowEx).
    attention: bool,
    /// A group's button: the apps in it (app_groups.rs).
    group: Option<Rc<Vec<Item>>>,
}

impl Item {
    /// A pin shows its shortcut's icon, as the taskbar does (it can differ from the program's).
    fn icon_path(&self) -> &str {
        self.pin.as_ref().map_or(&self.exe, |p| &p.path)
    }
}

/// A left click with Shift/Ctrl, as on the taskbar: Shift = new instance, Ctrl+Shift = as
/// administrator (the "runas" verb), Ctrl = the app's next window. False for a plain click.
fn modified_click(item: &Item) -> bool {
    let (shift, ctrl) = (key_held(VK_SHIFT), key_held(VK_CONTROL));
    if !shift && !ctrl {
        return false;
    }
    hide_preview(true);
    if shift && ctrl {
        bounce(&item.key);
        launch_as_admin(&item.launch);
    } else if shift {
        bounce(&item.key);
        launch(&item.launch);
    } else {
        cycle_app(&item.key, Some(&item.launch));
    }
    true
}

/// The plate behind the icon: as tall as the slot (room for the icon and, under it, the indicator,
/// like the Windows 11 button), 4 px narrower so neighbouring plates keep a gap. Whole device px.
fn plate_box() -> Style {
    let plate = ui::app::plate() as f32;
    let inset = ((ui::app::slot() - ui::app::plate()) / 2.0) as f32;
    let tile_h = ui::tile::height() as f32;
    let s = Style::new().absolute().radius(device_px(8.0, false) as f32);
    // Narrower along the dock: across a row, down a side-edge column.
    if dock_vertical() {
        s.left(0).top(inset).w(tile_h).h(plate)
    } else {
        s.top(0).left(inset).w(plate).h(tile_h)
    }
}

/// The running indicator sits under the icon with a 3 px gap, inside the plate's bottom edge, as on
/// the Windows 11 taskbar; on a short bar it keeps at least 1 px from the edge.
fn indicator_bottom() -> f32 {
    let below = (ui::tile::height() - ui::app::icon()) / 2.0;
    device_px(1.0, false).max(device_px(below - device_px(3.0, false) - device_px(3.0, false), false)) as f32
}

/// Where the running indicator sits, as the taskbar draws it: under the icon on a bar at the
/// bottom or the top, left of it on a bar at either side. The pill lies along that side.
fn indicator_box() -> Style {
    let at = indicator_bottom();
    if dock_vertical() {
        Style::new()
            .absolute()
            .left(at)
            .top(0)
            .bottom(0)
            .justify(Justify::Center)
    } else {
        Style::new().absolute().bottom(at).left(0).right(0).align(Align::Center)
    }
}

/// Progress the app reports on its button (ITaskbarList3), from the dock's host or Explorer's.
fn app_progress_of(exe: &str) -> Option<ButtonProgress> {
    progress_for(exe).or_else(|| {
        // Apps started before the dock report progress to Explorer only.
        let value = crate::services::explorer_buttons::explorer_state_for(exe)?.progress?;
        Some(ButtonProgress {
            key: exe.to_lowercase(),
            state: 2,
            value,
        })
    })
}

/// Drawn like Windows 11: a bar along the bottom of the slot in place of the running pill. Accent
/// while running, yellow paused, red on error; indeterminate fills the whole track.
/// Indeterminate progress pulses (fades in and out) all along the track.
fn app_progress(exe: &str, accent: &str) -> Option<El> {
    let p = app_progress_of(exe)?;
    let color = if p.state & 4 != 0 {
        ui::DANGER.to_string()
    } else if p.state & 8 != 0 {
        "#fce100".to_string()
    } else {
        accent.to_string()
    };
    let indeterminate = p.state & 1 != 0;
    let pulse = indeterminate.then(|| {
        Animation::new(StateStyle::new().opacity(0.25), 800.0)
            .infinite()
            .alternate()
            .easing(Easing::EaseInOut)
    });
    // Along the plate's bottom edge, where the running indicator sits, on whole device pixels.
    let inset = device_px(5.0, false) as f32;
    let vertical = dock_vertical();
    let (slot, plate, tile_h) = (
        ui::app::slot() as f32,
        ui::app::plate() as f32,
        ui::tile::height() as f32,
    );
    // In a side-edge column the plate is as wide as the tile: the bar runs under the icon across it.
    let track = if vertical { tile_h } else { plate } - inset * 2.0;
    let height = device_px(3.0, false) as f32;
    let fill = if indeterminate {
        track
    } else {
        height.max(device_px((track as f64) * p.value, false) as f32)
    };
    Some(
        view()
            .s(|s| {
                let s = s.absolute();
                let s = if vertical {
                    s.bottom((slot - plate) / 2.0 + device_px(2.0, false) as f32)
                        .left(inset)
                } else {
                    s.bottom(indicator_bottom()).left((slot - plate) / 2.0 + inset)
                };
                s.w(track).h(height).radius(height / 2.0).bg("rgba(var(--ink),0.18)")
            })
            .child(view().s(|s| {
                s.w(fill)
                    .h(height)
                    .radius(height / 2.0)
                    .bg(color.as_str())
                    .transition(Prop::Width, 250.0, Easing::EaseOut)
                    .animation(pulse)
            })),
    )
}

/// Unread count (or the app's own overlay picture) on the icon's top-right corner.
fn app_badge(exe: &str) -> Option<El> {
    if crate::focus::on() {
        return None;
    }
    let badge = badge_for(exe)?;
    if badge.text.is_empty()
        && let Some(img) = badge.image
    {
        return Some(image(img.0, 16, 16, Fit::Contain).s(|s| s.absolute().top(4).right(2).radius(0)));
    }
    let text = !badge.text.is_empty();
    let long = badge.text.chars().count() > 1;
    let dot = view().s(|s| {
        let s = s
            .absolute()
            .top(3)
            .right(if long { 0 } else { 3 })
            .min_w(if text { 16 } else { 9 })
            .h(if text { 16 } else { 9 });
        let s = if text { s.padding((0.0, 4.0)) } else { s };
        s.radius(8)
            .bg(ui::DANGER)
            .border_width(1.5)
            .border_color(ui::dock::BACKGROUND)
            .align(Align::Center)
            .justify(Justify::Center)
    });
    Some(if text {
        dot.child(label(badge.text, 10, "#fff").s(|s| s.weight(700).line_height(1.0)))
    } else {
        dot
    })
}

/// Running: a short grey pill; in front (or asking for attention): a longer one, accent or orange.
/// Hidden while the app shows progress (`progress`), which takes its place.
fn indicator(running: bool, active: bool, attention: bool, accent: &str, progress: bool) -> El {
    let long = device_px(if active || attention { 16.0 } else { 6.0 }, true) as f32;
    let thick = device_px(3.0, false) as f32;
    let color = if !running {
        "transparent".to_string()
    } else if attention {
        "#f7630c".to_string()
    } else if active {
        accent.to_string()
    } else {
        "rgba(var(--ink),0.55)".to_string()
    };
    let shown = config::get(|c| c.running_indicator) && !progress;
    view()
        .style(indicator_box())
        .s(|s| s.opacity(if shown { 1.0 } else { 0.0 }))
        .child(view().s(|s| {
            let s = if dock_vertical() {
                s.h(long).w(thick)
            } else {
                s.w(long).h(thick)
            };
            s.radius(thick / 2.0)
                .bg(color.as_str())
                .transition(Prop::Width, 180.0, Easing::EaseOut)
                .transition(Prop::Height, 180.0, Easing::EaseOut)
        }))
}

/// The front app's plate tinted with the Windows accent colour, or the orange of an app asking for
/// attention, as on the taskbar.
fn tint_plate(style: Style, attention: bool, accent: &str) -> El {
    let (bg, edge) = if attention {
        ("rgba(247,99,12,0.32)".to_string(), "rgba(247,99,12,0.55)")
    } else {
        (format!("{accent}2e"), "rgba(var(--ink),0.06)")
    };
    view()
        .style(style)
        .s(|s| s.bg(bg.as_str()).border_width(1).border_color(edge))
}

fn placeholder(name: &str, style: Style) -> El {
    let first: String = name.chars().next().map(String::from).unwrap_or_default();
    view()
        .s(|s| {
            s.radius(8)
                .bg("rgba(var(--ink),0.16)")
                .align(Align::Center)
                .justify(Justify::Center)
        })
        .style(style)
        .child(label(first, 14, "#fff").s(|s| s.weight(700)))
}

type Action = Rc<dyn Fn()>;

/// What a button needs for dragging: its widget instance, how a move is made, its look's slide.
struct DragOf {
    instance: String,
    on_move: MoveFn,
    on_group: MoveFn,
    shift: f32,
}

/// The ring on a button a dragged one rests on: dropped now, the two form a group.
fn group_ring(key: &str, accent: &str) -> Option<El> {
    (app_drag().group == key).then(|| {
        view()
            .style(plate_box())
            .s(|s| s.bg("rgba(var(--ink),0.10)").border_width(2).border_color(accent))
    })
}

/// One app's button, icon only (the taskbar combining its windows).
fn app_icon(item: &Rc<Item>, index: usize, accent: &str, on_click: Action, on_menu: Action, drag: DragOf) -> El {
    // Sharp when magnified: the bitmap is read once at the largest size the icon reaches.
    let metrics = dock_metrics();
    let magnified = magnifying();
    let icon = icon_for(
        item.icon_path(),
        if magnified {
            peak_size(&metrics)
        } else {
            ui::app::icon() as f32
        },
    );
    let magnify = magnify_styles(RowId::Dock, index, &metrics);
    let (w, h) = axis_box(ui::app::slot() as f32, ui::tile::height() as f32);
    let size = ui::app::icon() as f32;
    let launch_path = item.launch.clone();
    let bounce_key = item.key.clone();
    // Middle button: a new instance, as on the taskbar.
    let middle = move || {
        if take_panned() {
            return;
        }
        hide_preview(true);
        bounce(&bounce_key);
        launch(&launch_path);
    };
    let menu_inner = on_menu.clone();
    let on_menu: Action = Rc::new(move || {
        hide_preview(true);
        menu_inner();
    });
    let key = item.key.clone();
    // The pointer resting on the icon opens its window previews; not while a button is dragged.
    let on_hover: Rc<dyn Fn(bool)> = Rc::new(move |h| hover_app(&key, h && app_drag().source.is_empty()));
    let reach = hit_reach(
        ui::tile::height() as f32,
        Some(on_click.clone()),
        Some(on_menu.clone()),
        Some(on_hover.clone()),
    )
    .map(|r| {
        app_drag_props(
            r.on_middle_click(middle.clone()),
            &drag.instance,
            &item.order_key,
            drag.on_move.clone(),
            drag.on_group.clone(),
        )
    });
    // The look slides while a button is dragged; the slot (and its hit area) stays put.
    let mut look = view().style(shift_style(drag.shift));
    // "Podświetlenie Windows": the taskbar's hover plate, under the front/attention plate's tint.
    if windows_highlight() {
        look = look.child(view().style(plate_box()).style(windows_hover_plate()));
    }
    look = look.child(group_ring(&item.order_key, accent));
    // The macOS effect draws no plate, as on the Dock: the grown icon would spill over it. The
    // indicator below still marks the app in front (accent) and one asking for attention (orange).
    if !magnified && (item.attention || (item.active && item.running)) {
        // Pulses a few times, then stays lit, like the taskbar's flashing button.
        let pulse = item.attention.then(|| {
            Animation::new(StateStyle::new().opacity(0.35), 600.0)
                .iterations(6.0)
                .alternate()
                .easing(Easing::EaseInOut)
        });
        look = look.child(tint_plate(plate_box(), item.attention, accent).s(|s| s.animation(pulse)));
    }
    // The icon grows up from its bottom edge (macOS magnification), with its stacked copy.
    let mut icon_box = view().s(|s| s.relative()).style(magnify.icon.clone());
    if let Some(px) = &icon {
        // Two or more windows: a faded copy of the icon sits just behind it, as Windows does.
        if item.windows > 1 && config::get(|c| c.stacked_icons) {
            icon_box = icon_box.child(
                image(px.clone(), size, size, Fit::Contain)
                    .s(|s| s.absolute().top(-3).left(3).opacity(0.4).radius(0))
                    .style(magnify.icon.clone()),
            );
        }
        icon_box = icon_box.child(
            image(px.clone(), size, size, Fit::Contain)
                .s(|s| s.radius(0))
                .style(magnify.icon.clone()),
        );
    } else {
        icon_box = icon_box.child(placeholder(&item.name, magnify.icon.clone()));
    }
    // The badge follows the icon's corner as it grows; the plate and the indicators keep the slot's size.
    look = look
        .child(view().style(magnify.boxed).child(bounce_wrap(&item.key, icon_box)))
        .child(view().style(magnify.corner).child(app_badge(&item.exe)))
        .child(app_progress(&item.exe, accent))
        .child(indicator(
            item.running,
            item.active,
            item.attention,
            accent,
            app_progress_of(&item.exe).is_some(),
        ));
    let click = on_click.clone();
    let menu = on_menu.clone();
    let (k1, k2) = (item.key.clone(), item.key.clone());
    let dropped = item.clone();
    let dragged = app_drag().source == item.order_key;
    let button = pressable()
        // The window preview anchors above the icon by this id.
        .id(format!("app:{}", item.key))
        .on_click(move || click())
        .on_context_menu(move |_| menu())
        .on_hover(move |h| on_hover(h))
        .on_middle_click(middle)
        .on_file_drag_enter(move |_| drag_hover_app(&k1, true))
        .on_file_drag_leave(move || drag_hover_app(&k2, false))
        .on_file_drop(move |e| drop_on_app(&dropped, e.paths))
        .s(|s| {
            s.relative()
                .w(w)
                .h(h)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .radius(10)
                .group()
        })
        .style(icon_hover(true, true))
        .style(magnify.slot)
        .s(|s| s.opacity(if dragged { 0.4 } else { 1.0 }));
    app_drag_props(button, &drag.instance, &item.order_key, drag.on_move, drag.on_group)
        .child(reach)
        .child(look)
}

/// A window's own button (the taskbar set not to combine): its app's icon and the window title,
/// on a plate as wide as `slots` app slots. A click brings the window forward, or minimizes it when
/// it is already in front, as Explorer's ungrouped button does; right-click opens the app's menu.
fn window_button(
    item: &Rc<Item>,
    win: &AppWindow,
    slots: usize,
    d: &Desktop,
    accent: &str,
    on_menu: Action,
    drag: DragOf,
) -> El {
    let size = ui::app::icon() as f32;
    let icon = icon_for(item.icon_path(), size);
    let hwnd = win.hwnd;
    let active = d.active_hwnd == hwnd && !win.minimized;
    let attention = d.flashing.contains(&hwnd);
    let slot = ui::app::slot() as f32;
    let width = slots as f32 * slot;
    let inset = ((ui::app::slot() - ui::app::plate()) / 2.0) as f32;
    let tile_h = ui::tile::height() as f32;
    let it = item.clone();
    let on_click: Action = Rc::new(move || {
        if modified_click(&it) {
            return;
        }
        hide_preview(true);
        activate_window_button(hwnd);
    });
    let menu = on_menu.clone();
    let on_context: Action = Rc::new(move || {
        hide_preview(true);
        // Shift+right-click on an uncombined button: that window's own system menu, as on the taskbar.
        if key_held(VK_SHIFT) {
            let (x, y) = cursor_pos();
            if crate::native::app_info::popup_system_menu(crate::native::win32::from_key(hwnd), x, y) {
                return;
            }
        }
        menu();
    });
    let launch_path = item.launch.clone();
    let middle = move || {
        if !take_panned() {
            launch(&launch_path)
        }
    };
    let reach = hit_reach(tile_h, Some(on_click.clone()), Some(on_context.clone()), None).map(|r| {
        app_drag_props(
            r.on_middle_click(middle.clone()),
            &drag.instance,
            &item.order_key,
            drag.on_move.clone(),
            drag.on_group.clone(),
        )
    });
    let mut look = view().style(shift_style(drag.shift));
    look = look.child(group_ring(&item.order_key, accent));
    if attention || active {
        look = look.child(tint_plate(
            Style::new()
                .absolute()
                .top(0)
                .left(inset)
                .w(width - inset * 2.0)
                .h(tile_h)
                .radius(device_px(8.0, false) as f32),
            attention,
            accent,
        ));
    }
    let glyph = match icon {
        Some(px) => image(px, size, size, Fit::Contain).s(|s| s.radius(0).shrink(0)),
        None => view().s(|s| s.w(size).h(size).radius(8).bg("rgba(var(--ink),0.16)").shrink(0)),
    };
    let title = if win.title.is_empty() {
        item.name.clone()
    } else {
        win.title.clone()
    };
    look = look
        .child(
            row()
                .s(|s| {
                    s.absolute()
                        .top(0)
                        .bottom(0)
                        .left((slot - size) / 2.0)
                        .right(inset + device_px(6.0, false) as f32)
                        .align(Align::Center)
                        .gap(device_px(8.0, false) as f32)
                })
                .child(glyph)
                .child(label(title, 12, ui::TEXT).s(|s| s.flex(1).min_w(0).nowrap().ellipsis().clip())),
        )
        .child(app_progress(&item.exe, accent))
        .child(indicator(
            true,
            active,
            attention,
            accent,
            app_progress_of(&item.exe).is_some(),
        ));
    let click = on_click.clone();
    let dragged = app_drag().source == item.order_key;
    let button = pressable()
        .id(format!("win:{hwnd}"))
        .on_click(move || click())
        .on_context_menu(move |_| on_context())
        .on_middle_click(middle)
        .s(|s| {
            s.relative()
                .w(width)
                .h(tile_h)
                .cursor(crate::ui::Cursor::Pointer)
                .radius(10)
        })
        .style(icon_hover(true, false))
        .s(|s| s.opacity(if dragged { 0.4 } else { 1.0 }));
    app_drag_props(button, &drag.instance, &item.order_key, drag.on_move, drag.on_group)
        .child(reach)
        .child(look)
}

/// The count of a group's apps on its button's corner.
fn count_badge(n: usize) -> El {
    view()
        .s(|s| {
            s.absolute()
                .top(1)
                .right(if n > 9 { 0 } else { 1 })
                .min_w(14)
                .h(14)
                .padding((0.0, 3.0))
                .radius(7)
                .bg("#4a4a52")
                .border_width(1.5)
                .border_color(ui::dock::BACKGROUND)
                .align(Align::Center)
                .justify(Justify::Center)
        })
        .child(label(n.to_string(), 9, "#fff").s(|s| s.weight(700).line_height(1.0)))
}

/// A group's button, collapsed: its apps' icons 2×2 on a plate, their count on the corner, lit
/// while one of them is in front or asks for attention. A click opens the group's flyout.
fn group_icon(item: &Rc<Item>, index: usize, accent: &str, on_click: Action, on_menu: Action, drag: DragOf) -> El {
    let members = item.group.clone().unwrap_or_default();
    let metrics = dock_metrics();
    let magnified = magnifying();
    let magnify = magnify_styles(RowId::Dock, index, &metrics);
    let (w, h) = axis_box(ui::app::slot() as f32, ui::tile::height() as f32);
    // A little larger than an icon (within the hover plate), so the four small ones can be told apart.
    let size = (ui::app::icon() + device_px(4.0, true)).min(ui::app::plate()) as f32;
    let gap = device_px(1.0, false) as f32;
    let pad = device_px(2.0, false) as f32;
    let cell = (((size - 2.0 * pad - gap) / 2.0).floor()).max(4.0);
    let mini = |m: Option<&Item>| match m.and_then(|m| icon_for(m.icon_path(), cell)) {
        Some(px) => image(px, cell, cell, Fit::Contain).s(|s| s.radius(0)),
        None => view().s(|s| s.w(cell).h(cell)),
    };
    let grid = column()
        .s(|s| s.gap(gap))
        .child(
            row()
                .s(|s| s.gap(gap))
                .child(mini(members.first()))
                .child(mini(members.get(1))),
        )
        .child(
            row()
                .s(|s| s.gap(gap))
                .child(mini(members.get(2)))
                .child(mini(members.get(3))),
        );
    let plate = view()
        .s(|s| {
            s.relative()
                .radius(device_px(8.0, false) as f32)
                .bg("rgba(var(--ink),0.12)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.10)")
                .align(Align::Center)
                .justify(Justify::Center)
        })
        .style(if magnified {
            magnify.icon.clone()
        } else {
            Style::new().w(size).h(size)
        })
        .child(grid);
    let reach = hit_reach(
        ui::tile::height() as f32,
        Some(on_click.clone()),
        Some(on_menu.clone()),
        None,
    )
    .map(|r| {
        app_drag_props(
            r,
            &drag.instance,
            &item.order_key,
            drag.on_move.clone(),
            drag.on_group.clone(),
        )
    });
    let mut look = view().style(shift_style(drag.shift));
    if windows_highlight() {
        look = look.child(view().style(plate_box()).style(windows_hover_plate()));
    }
    look = look.child(group_ring(&item.order_key, accent));
    if !magnified && (item.attention || (item.active && item.running)) {
        look = look.child(tint_plate(plate_box(), item.attention, accent));
    }
    look = look
        .child(view().style(magnify.boxed).child(bounce_wrap(&item.key, plate)))
        .child(view().style(magnify.corner).child(count_badge(members.len())))
        .child(indicator(item.running, item.active, item.attention, accent, false));
    let (click, menu) = (on_click.clone(), on_menu.clone());
    let dragged = app_drag().source == item.order_key;
    let button = pressable()
        .id(format!("app:{}", item.key))
        .on_click(move || click())
        .on_context_menu(move |_| menu())
        .s(|s| {
            s.relative()
                .w(w)
                .h(h)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .radius(10)
                .group()
        })
        .style(icon_hover(true, true))
        .style(magnify.slot)
        .s(|s| s.opacity(if dragged { 0.4 } else { 1.0 }));
    app_drag_props(button, &drag.instance, &item.order_key, drag.on_move, drag.on_group)
        .child(reach)
        .child(look)
}

fn groups_of(ctx: &Ctx) -> Vec<AppGroup> {
    serde_json::from_value(ctx.get("groups")).unwrap_or_default()
}

/// Saves the groups and the dock's order together (one save, one render).
fn save_groups(ctx: &Ctx, groups: &[AppGroup], order: &[String]) {
    ctx.set_quiet(
        "groups",
        serde_json::to_value(groups).unwrap_or(Value::Array(Vec::new())),
    );
    let mut order = order.to_vec();
    order.truncate(200);
    ctx.set("order", json!(order));
}

/// The dock's order as shown now, then the remembered places of apps closed meanwhile.
fn current_order(ctx: &Ctx, shown: &[String]) -> Vec<String> {
    let old: Vec<String> = serde_json::from_value(ctx.get("order")).unwrap_or_default();
    let mut keys = shown.to_vec();
    keys.extend(old.into_iter().filter(|k| !shown.contains(k)));
    keys
}

fn apps_pl(n: usize) -> String {
    format!(
        "{n} {}",
        crate::util::plural_pl(n, "aplikacja", "aplikacje", "aplikacji")
    )
}

/// A click on a group's app: as a click on its own button, starting it when it is not running.
fn activate_member(group_key: &str, m: &Item) {
    if !m.running {
        bounce(group_key);
    }
    activate_app(&m.key, Some(&m.launch));
}

/// The group's flyout: its apps' icons in a grid, as the overflow's; right-click on one opens
/// its own menu.
fn open_group(ctx: &Ctx, group: &Item) {
    hide_preview(true);
    let Some(members) = group.group.clone() else { return };
    let entries = members
        .iter()
        .map(|m| {
            let (it, menu_item, c, key) = (m.clone(), m.clone(), ctx.clone(), group.key.clone());
            MenuItem::new(&m.name, move || activate_member(&key, &it))
                .icon(glyph::WINDOW)
                .image(icon_for(m.icon_path(), 32.0))
                .on_context_menu(move || show_menu(&c, &menu_item))
        })
        .collect();
    show_dock_menu(Menu {
        title: "Grupa aplikacji".into(),
        subtitle: apps_pl(members.len()),
        grid: true,
        sections: vec![entries],
        ..Default::default()
    });
}

/// Right-click on a group: its apps, and ungrouping them.
fn group_menu(ctx: &Ctx, group: &Item) {
    hide_preview(true);
    let Some(members) = group.group.clone() else { return };
    let rows = members
        .iter()
        .map(|m| {
            let (it, key) = (m.clone(), group.key.clone());
            MenuItem::new(&m.name, move || activate_member(&key, &it))
                .icon(glyph::WINDOW)
                .image(icon_for(m.icon_path(), 16.0))
        })
        .collect();
    let id = group
        .key
        .strip_prefix(app_groups::PREFIX)
        .unwrap_or_default()
        .to_string();
    let c = ctx.clone();
    show_dock_menu(Menu {
        title: "Grupa aplikacji".into(),
        subtitle: apps_pl(members.len()),
        sections: vec![
            rows,
            vec![
                MenuItem::new("Rozgrupuj", move || {
                    let order = current_order(&c, &[]);
                    let (groups, order) = app_groups::ungroup(&groups_of(&c), &order, &id);
                    save_groups(&c, &groups, &order);
                })
                .icon(glyph::GRID),
            ],
        ],
        ..Default::default()
    });
}

/// The taskbar's overflow button: apps without room on the bar sit behind "•••", in a flyout, as
/// Windows 11 does when the taskbar fills up.
fn overflow_button(items: Vec<Rc<Item>>, index: usize, on_menu: Rc<dyn Fn(&Item)>, on_group: Rc<dyn Fn(&Item)>) -> El {
    let magnify = magnify_styles(RowId::Dock, index, &dock_metrics());
    let attention = items.iter().any(|i| i.attention);
    let open: Action = Rc::new(move || {
        hide_preview(true);
        let entries = items
            .iter()
            .map(|item| {
                let (it, menu_item, on_menu, on_group) =
                    (item.clone(), item.clone(), on_menu.clone(), on_group.clone());
                MenuItem::new(&item.name, move || {
                    if it.group.is_some() {
                        on_group(&it)
                    } else {
                        activate_app(&it.key, Some(&it.launch))
                    }
                })
                .icon(glyph::WINDOW)
                .image(icon_for(item.icon_path(), 32.0))
                .on_context_menu(move || on_menu(&menu_item))
            })
            .collect();
        show_dock_menu(Menu {
            title: "Więcej aplikacji".into(),
            grid: true,
            sections: vec![entries],
            ..Default::default()
        });
    });
    let (w, h) = axis_box(ui::app::slot() as f32, ui::tile::height() as f32);
    let click = open.clone();
    pressable()
        .on_click(move || click())
        .s(|s| {
            s.relative()
                .w(w)
                .h(h)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .radius(10)
        })
        .style(icon_hover(true, false))
        .style(magnify.slot)
        .child(hit_reach(ui::tile::height() as f32, Some(open), None, None))
        .child(
            label("\u{E712}", 16, if attention { ui::ORANGE } else { ui::TEXT })
                .s(|s| s.font(crate::menu::FLUENT_FONT).line_height(1.0)),
        )
}

/// Width of a labelled button, in app slots: at most LABEL_MAX, never below LABEL_MIN (then the
/// taskbar combines or overflows).
const LABEL_MAX: usize = 4;
const LABEL_MIN: usize = 2;

/// One button of the row: an app (icon only), or one window of it with its title.
struct Button {
    item: Rc<Item>,
    win: Option<AppWindow>,
}

struct Layout {
    visible: Vec<Button>,
    overflow: Vec<Rc<Item>>,
    slots: Vec<usize>,
    /// Scroll mode with more buttons than room: the first shown, how many, of how many, and
    /// the furthest first button.
    scroll: Option<(usize, usize, usize, usize)>,
}

/// The buttons for Settings > Taskbar > "Combine taskbar buttons and hide labels" (TaskbarGlomLevel),
/// as Explorer lays them out: 0 always, one icon per app; 1 when the taskbar is full, one labelled
/// button per window while they fit, combined icons once they do not; 2 never, labelled buttons that
/// narrow and then overflow behind "•••". Apps that are not running keep an icon-only button. A
/// side-edge column has no room for labels: it always combines.
fn layout_buttons(instance_id: &str, items: &[Rc<Item>], d: &Desktop) -> Layout {
    let glom = taskbar_prefs::with(|p| p.glom);
    let scroll = config::get(|c| c.overflow == config::Overflow::Scroll);
    let offset = scroll_offset(instance_id);
    let combined = || {
        let room = app_room(instance_id, items.len());
        if scroll && items.len() > room {
            let (start, shown, last) = scroll_window(&vec![1; items.len()], room, offset);
            return Layout {
                visible: items[start..start + shown]
                    .iter()
                    .map(|item| Button {
                        item: item.clone(),
                        win: None,
                    })
                    .collect(),
                overflow: Vec::new(),
                slots: vec![1; shown],
                scroll: Some((start, shown, items.len(), last)),
            };
        }
        let cut = room.saturating_sub(1);
        let (shown, overflow) = if items.len() > room {
            (&items[..cut], items[cut..].to_vec())
        } else {
            (items, Vec::new())
        };
        Layout {
            visible: shown
                .iter()
                .map(|item| Button {
                    item: item.clone(),
                    win: None,
                })
                .collect(),
            overflow,
            slots: vec![1; shown.len()],
            scroll: None,
        }
    };
    if glom == 0 || dock_vertical() {
        return combined();
    }
    let buttons: Vec<Button> = items
        .iter()
        .flat_map(|item| {
            let wins: Vec<AppWindow> = if item.running {
                d.apps
                    .iter()
                    .find(|a| a.key == item.key)
                    .map(|a| a.windows.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if wins.is_empty() {
                vec![Button {
                    item: item.clone(),
                    win: None,
                }]
            } else {
                wins.into_iter()
                    .map(|w| Button {
                        item: item.clone(),
                        win: Some(w),
                    })
                    .collect()
            }
        })
        .collect();
    let labelled = buttons.iter().filter(|b| b.win.is_some()).count();
    let icons = buttons.len() - labelled;
    let room = app_room(instance_id, icons + labelled * LABEL_MAX);
    let per = if labelled > 0 {
        LABEL_MAX.min(((room as f64 - icons as f64) / labelled as f64).floor().max(0.0) as usize)
    } else {
        LABEL_MAX
    };
    if per >= LABEL_MIN {
        let slots = buttons.iter().map(|b| if b.win.is_some() { per } else { 1 }).collect();
        return Layout {
            visible: buttons,
            overflow: Vec::new(),
            slots,
            scroll: None,
        };
    }
    if glom == 1 {
        return combined();
    }
    if scroll {
        // Never combine, and no room: the narrowest labels, scrolled.
        let widths: Vec<usize> = buttons
            .iter()
            .map(|b| if b.win.is_some() { LABEL_MIN } else { 1 })
            .collect();
        let (start, shown, last) = scroll_window(&widths, room, offset);
        let total = buttons.len();
        return Layout {
            visible: buttons.into_iter().skip(start).take(shown).collect(),
            overflow: Vec::new(),
            slots: widths[start..start + shown].to_vec(),
            scroll: Some((start, shown, total, last)),
        };
    }
    // Never combine, and still no room: the narrowest labels, the rest behind the overflow button.
    let mut visible = Vec::new();
    let mut slots = Vec::new();
    let mut hidden: Vec<Rc<Item>> = Vec::new();
    let mut used = 1;
    let mut full = false;
    for b in buttons {
        let w = if b.win.is_some() { LABEL_MIN } else { 1 };
        if full || used + w > room {
            full = true;
            if !hidden.iter().any(|i| Rc::ptr_eq(i, &b.item)) {
                hidden.push(b.item.clone());
            }
            continue;
        }
        used += w;
        slots.push(w);
        visible.push(b);
    }
    // In the items' order, each once.
    let overflow = items
        .iter()
        .filter(|i| hidden.iter().any(|h| Rc::ptr_eq(h, i)))
        .cloned()
        .collect();
    Layout {
        visible,
        overflow,
        slots,
        scroll: None,
    }
}

/// `items` in the saved order: known buttons take the saved sequence, unknown ones keep their place.
fn apply_order(items: Vec<Item>, order: &[String]) -> Vec<Item> {
    if order.is_empty() {
        return items;
    }
    let rank = |k: &str| order.iter().position(|o| o == k);
    let mut known: Vec<Item> = items.iter().filter(|i| rank(&i.order_key).is_some()).cloned().collect();
    known.sort_by_key(|i| rank(&i.order_key));
    let mut next = known.into_iter();
    items
        .into_iter()
        .map(|i| {
            if rank(&i.order_key).is_some() {
                next.next().unwrap_or(i)
            } else {
                i
            }
        })
        .collect()
}

fn dock_pins(ctx: &Ctx) -> Vec<DockPin> {
    serde_json::from_value(ctx.get("dockPins")).unwrap_or_default()
}

fn save_dock_pins(ctx: &Ctx, pins: &[DockPin]) {
    ctx.set(
        "dockPins",
        serde_json::to_value(pins).unwrap_or(Value::Array(Vec::new())),
    );
}

fn pin_to_dock(ctx: &Ctx, item: &Item) {
    let d = desktop();
    let Some(app) = d.apps.iter().find(|a| a.key == item.key) else {
        return;
    };
    let mut pins = dock_pins(ctx);
    if pins.iter().any(|p| p.key == app.key) {
        return;
    }
    pins.push(DockPin {
        path: app.exe.clone(),
        key: app.key.clone(),
        program: app.program.clone(),
        name: app.name.clone(),
    });
    save_dock_pins(ctx, &pins);
}

fn unpin_from_dock(ctx: &Ctx, pin: &DockPin) {
    let mut pins = dock_pins(ctx);
    pins.retain(|p| p != pin);
    save_dock_pins(ctx, &pins);
}

fn is_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// The entries the Windows taskbar offers, in the dock's own menu above the icon.
fn show_menu(ctx: &Ctx, item: &Item) {
    let windows = desktop()
        .apps
        .into_iter()
        .find(|a| a.key == item.key)
        .map(|a| a.windows)
        .unwrap_or_default();
    let key = item.key.clone();
    // Shift+right-click, as on the taskbar: one window shows its own system menu; a group gets the
    // taskbar's group menu (restore, minimize or close all its windows).
    if key_held(VK_SHIFT) && !windows.is_empty() {
        let (x, y) = cursor_pos();
        if show_window_system_menu(&key, x, y) {
            return;
        }
        if windows.len() > 1 {
            let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
            show_dock_menu(Menu {
                title: item.name.clone(),
                subtitle: crate::util::open_windows_pl(windows.len()),
                image: icon_for(&item.exe, 28.0),
                sections: vec![
                    vec![
                        MenuItem::new("Przywróć wszystkie okna", move || restore_app(&k1)).icon(glyph::WINDOW),
                        MenuItem::new("Minimalizuj wszystkie okna", move || minimize_app(&k2)).icon(glyph::WINDOW),
                    ],
                    vec![
                        MenuItem::new("Zamknij wszystkie okna", move || close_app(&k3))
                            .icon("x")
                            .danger(),
                    ],
                ],
                ..Default::default()
            });
            return;
        }
    }
    show_dock_menu(app_menu(ctx, item));
}

/// The AppUserModelID Explorer keeps the app's jump list under: asked of a window, else of the pin.
fn jump_app_id(item: &Item, windows: &[AppWindow]) -> String {
    if let Some(w) = windows.first() {
        let id = app_id_for_window(crate::native::win32::from_key(w.hwnd));
        if !id.is_empty() {
            return id;
        }
    }
    let path = item
        .pin
        .as_ref()
        .map(|p| p.path.clone())
        .or_else(|| item.dock_pin.as_ref().map(|p| p.path.clone()))
        .unwrap_or_else(|| item.launch.clone());
    const APPS: &str = "shell:AppsFolder\\";
    if path.get(..APPS.len()).is_some_and(|p| p.eq_ignore_ascii_case(APPS)) {
        return path[APPS.len()..].to_string();
    }
    if path.to_lowercase().ends_with(".lnk") {
        return app_id_for_shortcut(&path);
    }
    if is_drive_path(&path) {
        default_app_id_for_program(&path)
    } else {
        String::new()
    }
}

/// The heading the taskbar gives each of the shell's own categories.
fn jump_title(c: &JumpCategory) -> String {
    match c.kind {
        JumpKind::Pinned => "Przypięte".into(),
        JumpKind::Recent => "Ostatnie".into(),
        JumpKind::Frequent => "Często używane".into(),
        JumpKind::Tasks => "Zadania".into(),
        JumpKind::Custom => c.title.clone(),
    }
}

thread_local! {
    static JUMP_ICONS: std::cell::RefCell<std::collections::HashMap<String, Option<Rc<crate::ui::image::Pixels>>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A jump-list row's icon: a link's own icon resource, else the shell's icon for the item.
fn jump_icon(path: &str, index: Option<i32>) -> Option<Rc<crate::ui::image::Pixels>> {
    if path.is_empty() {
        return None;
    }
    let Some(index) = index else {
        return icon_for(path, 16.0);
    };
    let px = (16.0 * crate::native::shell_icon::system_scale()).round() as u32;
    let key = format!("{},{index}|{px}", path.to_lowercase());
    let cached = JUMP_ICONS.with(|c| c.borrow().get(&key).cloned());
    let icon = match cached {
        Some(icon) => icon,
        None => {
            let icon = link_icon_pixels(path, index, px)
                .map(|p| Rc::new(crate::ui::image::Pixels::new(p.width, p.height, p.rgba)));
            JUMP_ICONS.with(|c| {
                let mut c = c.borrow_mut();
                if c.len() > 256 {
                    c.clear();
                }
                c.insert(key, icon.clone());
            });
            icon
        }
    };
    icon.or_else(|| icon_for(path, 16.0))
}

/// The app's menu: its jump list (pinned, recent/frequent, its own categories, tasks) above its
/// windows and the app's entries, as on the taskbar; pinning an item redraws the open menu in place.
fn app_menu(ctx: &Ctx, item: &Item) -> Menu {
    let windows = desktop()
        .apps
        .into_iter()
        .find(|a| a.key == item.key)
        .map(|a| a.windows)
        .unwrap_or_default();
    let key = item.key.clone();
    let menu_id = format!("jump:{}", item.key);
    let mut sections: Vec<Vec<MenuItem>> = Vec::new();
    let mut section_titles: Vec<Option<String>> = Vec::new();
    for category in read_jump_list(&jump_app_id(item, &windows)) {
        section_titles.push(Some(jump_title(&category)).filter(|t| !t.is_empty()));
        sections.push(
            category
                .items
                .into_iter()
                .map(|entry| {
                    let image = jump_icon(&entry.icon_path, entry.icon_index);
                    let open = entry.clone();
                    let mut row = MenuItem::new(&entry.label, move || open.open()).image(image.clone());
                    if image.is_none() {
                        row = row.icon("\u{E8A5}");
                    }
                    if entry.pinnable {
                        let (c, it, id, toggle) = (ctx.clone(), item.clone(), menu_id.clone(), entry.clone());
                        row = row.trailing(
                            if entry.pinned { glyph::UNPIN } else { glyph::PIN },
                            if entry.pinned {
                                "Odepnij od tej listy"
                            } else {
                                "Przypnij do tej listy"
                            },
                            move || {
                                toggle.toggle_pin();
                                update_dock_menu(&id, Some(app_menu(&c, &it)));
                            },
                        );
                    }
                    row
                })
                .collect(),
        );
    }
    let window_items: Vec<MenuItem> = windows
        .iter()
        .take(8)
        .map(|w| {
            let hwnd = w.hwnd;
            MenuItem::new(&w.title, move || focus_window(hwnd)).icon(glyph::WINDOW)
        })
        .collect();
    let launch_path = item.launch.clone();
    let bounce_key = item.key.clone();
    let mut actions = vec![
        MenuItem::new(if windows.is_empty() { "Otwórz" } else { "Nowe okno" }, move || {
            bounce(&bounce_key);
            launch(&launch_path)
        })
        .icon("plus"),
    ];
    if let Some(pin) = item.pin.clone() {
        actions.push(
            MenuItem::new("Odepnij od paska zadań", move || {
                unpin_from_taskbar(&pin);
            })
            .icon(glyph::UNPIN),
        );
    } else if let Some(pin) = item.dock_pin.clone() {
        let c = ctx.clone();
        actions.push(MenuItem::new("Odepnij od docka", move || unpin_from_dock(&c, &pin)).icon(glyph::UNPIN));
    } else {
        let (c, it) = (ctx.clone(), item.clone());
        actions.push(MenuItem::new("Przypnij do docka", move || pin_to_dock(&c, &it)).icon(glyph::PIN));
    }
    if is_drive_path(&item.exe) {
        let exe = item.exe.clone();
        actions.push(MenuItem::new("Otwórz lokalizację pliku", move || open_file_location(&exe)).icon("folder"));
    }
    if app_groups::group_of(&groups_of(ctx), &item.order_key).is_some() {
        let (c, key) = (ctx.clone(), item.order_key.clone());
        actions.push(
            MenuItem::new("Usuń z grupy", move || {
                let order = current_order(&c, &[]);
                let (groups, order) = app_groups::remove_member(&groups_of(&c), &order, &key);
                save_groups(&c, &groups, &order);
            })
            .icon(glyph::GRID),
        );
    }
    let mut close = Vec::new();
    if !windows.is_empty() {
        // Settings > System > For developers > End task: above "Close", as on the taskbar.
        if taskbar_prefs::with(|p| p.end_task) {
            let k = key.clone();
            close.push(
                MenuItem::new("Zakończ zadanie", move || end_task(&k))
                    .icon(glyph::END_TASK)
                    .danger(),
            );
        }
        let label = if windows.len() > 1 {
            format!(
                "Zamknij {} {}",
                windows.len(),
                crate::util::plural_pl(windows.len(), "okno", "okna", "okien")
            )
        } else {
            "Zamknij okno".into()
        };
        let k = key.clone();
        close.push(MenuItem::new(&label, move || close_app(&k)).icon("x").danger());
    }
    let subtitle = match windows.len() {
        0 => "Nie jest otwarta".to_string(),
        1 => "1 otwarte okno".to_string(),
        n => crate::util::open_windows_pl(n),
    };
    sections.extend([window_items, actions, close]);
    Menu {
        id: Some(menu_id),
        title: item.name.clone(),
        subtitle,
        image: icon_for(&item.exe, 28.0),
        sections,
        section_titles,
        ..Default::default()
    }
}

/// The buttons, from the Windows taskbar's pins (same apps, same order; pin, unpin and reorder
/// there), the dock's own pins, and then the open apps that are pinned nowhere.
fn items_of(ctx: &Ctx, d: &Desktop) -> Vec<Item> {
    let attention = |key: &str| {
        d.apps
            .iter()
            .find(|a| a.key == key)
            .is_some_and(|a| a.windows.iter().any(|w| d.flashing.contains(&w.hwnd)))
    };
    // As the taskbar matches a pin: by AppUserModelID, else (windows that set none) by program.
    let app_for = |key: &str, program: &str| {
        d.apps
            .iter()
            .find(|a| a.key == key)
            .or_else(|| d.apps.iter().find(|a| !a.explicit_id && a.program == program))
    };
    let mut items: Vec<Item> = Vec::new();
    for pin in taskbar_pins().items {
        let app = app_for(&pin.key, &pin.program);
        let key = app.map_or(pin.key.clone(), |a| a.key.clone());
        if items.iter().any(|i| i.key == key) {
            continue;
        }
        items.push(Item {
            order_key: pin.key.clone(),
            exe: pin.exe.clone(),
            launch: pin.path.clone(),
            name: if pin.name.is_empty() {
                pretty_name(&pin.exe)
            } else {
                pin.name.clone()
            },
            running: app.is_some(),
            active: d.active_key == key,
            windows: app.map_or(0, |a| a.windows.len()),
            attention: attention(&key),
            pin: Some(pin),
            dock_pin: None,
            group: None,
            key,
        });
    }
    // Then the dock's own pins, in the order they were pinned.
    for pin in dock_pins(ctx) {
        let app = app_for(&pin.key, &pin.program);
        let key = app.map_or(pin.key.clone(), |a| a.key.clone());
        if items.iter().any(|i| i.key == key) {
            continue;
        }
        items.push(Item {
            order_key: pin.key.clone(),
            exe: app.map_or(pin.path.clone(), |a| a.exe.clone()),
            launch: pin.path.clone(),
            name: app.map_or(pin.name.clone(), |a| a.name.clone()),
            running: app.is_some(),
            active: d.active_key == key,
            windows: app.map_or(0, |a| a.windows.len()),
            attention: attention(&key),
            pin: None,
            dock_pin: Some(pin),
            group: None,
            key,
        });
    }
    if ctx.get("showUnpinned") != Value::Bool(false) {
        for app in &d.apps {
            if items.iter().any(|i| i.key == app.key) {
                continue;
            }
            items.push(Item {
                key: app.key.clone(),
                order_key: app.key.clone(),
                exe: app.exe.clone(),
                launch: app.exe.clone(),
                pin: None,
                dock_pin: None,
                name: app.name.clone(),
                running: true,
                active: d.active_key == app.key,
                windows: app.windows.len(),
                attention: attention(&app.key),
                group: None,
            });
        }
    }
    let order: Vec<String> = serde_json::from_value(ctx.get("order")).unwrap_or_default();
    apply_order(collapse_groups(items, &groups_of(ctx)), &order)
}

/// Each group with two or more of its apps here becomes one button in place of the first.
fn collapse_groups(items: Vec<Item>, groups: &[AppGroup]) -> Vec<Item> {
    if groups.is_empty() {
        return items;
    }
    let keys: Vec<String> = items.iter().map(|i| i.order_key.clone()).collect();
    app_groups::collapse(&keys, groups)
        .into_iter()
        .map(|slot| match slot {
            Slot::One(i) => items[i].clone(),
            Slot::Group(g, at) => {
                let members: Vec<Item> = at.iter().map(|&i| items[i].clone()).collect();
                let key = app_groups::group_key(&groups[g].id);
                Item {
                    key: key.clone(),
                    order_key: key,
                    exe: String::new(),
                    launch: String::new(),
                    pin: None,
                    dock_pin: None,
                    name: members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", "),
                    running: members.iter().any(|m| m.running),
                    active: members.iter().any(|m| m.active),
                    windows: members.iter().map(|m| m.windows).sum(),
                    attention: members.iter().any(|m| m.attention),
                    group: Some(Rc::new(members)),
                }
            }
        })
        .collect()
}

fn view_apps(ctx: &Ctx) -> El {
    let d = desktop();
    let accent = taskbar_prefs::with(|p| p.accent.clone());
    let items: Vec<Rc<Item>> = items_of(ctx, &d).into_iter().map(Rc::new).collect();
    // No room for every icon: the last slot becomes the overflow button, as on the taskbar.
    // Labelled per-window buttons when Windows is set not to combine (TaskbarGlomLevel).
    let Layout {
        visible,
        overflow,
        slots,
        scroll,
    } = layout_buttons(ctx.instance_id(), &items, &d);
    let used: usize = slots.iter().sum();
    set_app_count(ctx.instance_id(), used + usize::from(!overflow.is_empty()));
    // In the order the buttons were dragged to (the dock's own: see AppDrag).
    let keys: Vec<String> = items.iter().map(|i| i.order_key.clone()).collect();
    let c = ctx.clone();
    let on_move: MoveFn = Rc::new(move |source: &str, target: &str| {
        let mut keys = keys.clone();
        let (Some(from), Some(to)) = (
            keys.iter().position(|k| k == source),
            keys.iter().position(|k| k == target),
        ) else {
            return;
        };
        if from == to {
            return;
        }
        let k = keys.remove(from);
        keys.insert(to, k);
        // Apps closed now keep their remembered place for when they open again.
        let old: Vec<String> = serde_json::from_value(c.get("order")).unwrap_or_default();
        let rest: Vec<String> = old.into_iter().filter(|k| !keys.contains(k)).collect();
        keys.extend(rest);
        keys.truncate(200);
        c.set("order", json!(keys));
    });
    // Dropped after resting on another button: one group of both, where that button is.
    let shown: Vec<String> = items.iter().map(|i| i.order_key.clone()).collect();
    let c = ctx.clone();
    let on_group: MoveFn = Rc::new(move |source: &str, target: &str| {
        let order = current_order(&c, &shown);
        let id = config::new_instance_id("g");
        let id = id.strip_prefix("g-").unwrap_or(&id).to_string();
        let (groups, order) = app_groups::join(&groups_of(&c), &order, source, target, &id);
        save_groups(&c, &groups, &order);
    });
    // While a button is dragged, the looks slide to show the order it would leave.
    let visible_keys: Vec<String> = visible.iter().map(|b| b.item.order_key.clone()).collect();
    let shifts = app_shifts(ctx.instance_id(), &visible_keys, &slots);
    let drag_of = |i: usize| DragOf {
        instance: ctx.instance_id().to_string(),
        on_move: on_move.clone(),
        on_group: on_group.clone(),
        shift: shifts[i],
    };
    let vertical = dock_vertical();
    let tile_h = ui::tile::height() as f32;
    let mut root = view().s(|s| {
        let s = if vertical {
            s.column().w(tile_h)
        } else {
            s.row().h(tile_h)
        };
        s.relative().align(Align::Center).gap(0).shrink(0)
    });
    // Scroll mode: Shift or Ctrl with the wheel, or a middle-button drag, moves the row a slot at a
    // time; a chevron at either end says more is there.
    if let Some((start, shown, total, last)) = scroll {
        let (i1, i2) = (ctx.instance_id().to_string(), ctx.instance_id().to_string());
        root = root
            .on_wheel(move |delta| {
                if !key_held(VK_SHIFT) && !key_held(VK_CONTROL) {
                    return;
                }
                let steps = delta.abs().ceil().max(1.0) as i64 * if delta > 0.0 { -1 } else { 1 };
                let next = (scroll_offset(&i1).min(last) as i64 + steps).clamp(0, last as i64) as usize;
                set_scroll(&i1, next);
            })
            .on_pointer_move(move |e| pan(&i2, if dock_vertical() { e.y } else { e.x }, last))
            .on_pointer_leave(|| PAN.with(|p| p.set(None)));
        let chevron = |forward: bool| {
            let code = match (vertical, forward) {
                (false, false) => "\u{E76B}",
                (false, true) => "\u{E76C}",
                (true, false) => "\u{E70E}",
                (true, true) => "\u{E70D}",
            };
            label(code, 9, ui::TEXT).s(move |s| {
                let s = s
                    .absolute()
                    .font(crate::menu::FLUENT_FONT)
                    .line_height(1.0)
                    .opacity(0.7)
                    .pointer_none();
                match (vertical, forward) {
                    (false, false) => s.left(-3),
                    (false, true) => s.right(-3),
                    (true, false) => s.top(-3),
                    (true, true) => s.bottom(-3),
                }
            })
        };
        if start > 0 {
            root = root.child(chevron(false).key("scroll-back"));
        }
        if start + shown < total {
            root = root.child(chevron(true).key("scroll-on"));
        }
    }
    let menu_for = |item: &Rc<Item>| -> Action {
        let (c, it) = (ctx.clone(), item.clone());
        Rc::new(move || show_menu(&c, &it))
    };
    let mut offset = 0;
    for (index, (b, &width)) in visible.iter().zip(&slots).enumerate() {
        let el = match &b.win {
            Some(win) => window_button(&b.item, win, width, &d, &accent, menu_for(&b.item), drag_of(index))
                .key(format!("win:{}", win.hwnd)),
            None if b.item.group.is_some() => {
                let (c1, c2, g1, g2) = (ctx.clone(), ctx.clone(), b.item.clone(), b.item.clone());
                group_icon(
                    &b.item,
                    dock_index(ctx.instance_id(), offset),
                    &accent,
                    Rc::new(move || open_group(&c1, &g1)),
                    Rc::new(move || group_menu(&c2, &g2)),
                    drag_of(index),
                )
                .key(b.item.key.clone())
            }
            None => {
                let it = b.item.clone();
                let on_click: Action = Rc::new(move || {
                    if modified_click(&it) {
                        return;
                    }
                    // Several windows: the list of them opens, as on the Windows taskbar.
                    if !click_app(&it.key) {
                        // Not running: the click starts it.
                        if !it.running {
                            bounce(&it.key);
                        }
                        activate_app(&it.key, Some(&it.launch));
                    }
                });
                app_icon(
                    &b.item,
                    dock_index(ctx.instance_id(), offset),
                    &accent,
                    on_click,
                    menu_for(&b.item),
                    drag_of(index),
                )
                .key(b.item.key.clone())
            }
        };
        root = root.child(el);
        offset += width;
    }
    if !overflow.is_empty() {
        let (c, c2) = (ctx.clone(), ctx.clone());
        let on_menu: Rc<dyn Fn(&Item)> = Rc::new(move |item: &Item| show_menu(&c, item));
        let on_group: Rc<dyn Fn(&Item)> = Rc::new(move |item: &Item| open_group(&c2, item));
        root = root
            .child(overflow_button(overflow, dock_index(ctx.instance_id(), used), on_menu, on_group).key("overflow"));
    }
    root
}

fn default_config() -> Map<String, Value> {
    json!({ "showUnpinned": true, "dockPins": [], "order": [], "groups": [] })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "apps",
            name: "Aplikacje",
            description: "Aplikacje przypięte do paska zadań Windows, przypięte do docka i otwarte. Prawy przycisk otwiera menu aplikacji. Przeciągnij aplikację na inną i przytrzymaj chwilę, aby utworzyć grupę.",
            category: Category::Apps,
        },
        |ctx| {
            watch_taskbar_pins();
            if !ctx.is_preview() {
                ctx.hold(windows_poller());
            }
            ctx.hold(acquire_badges());
        },
        |_, ctx, _| view_apps(ctx),
    )
    .config(default_config)
    .settings(vec![Setting::toggle("showUnpinned", "Pokazuj otwarte aplikacje, które nie są przypięte")])
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Eksplorator plików", || launch("explorer.exe")).icon("folder"),
            MenuItem::new("Przypinaj i porządkuj na pasku zadań Windows", || launch("ms-settings:taskbar")).icon("settings"),
        ]]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scrolled_row_never_runs_past_its_end() {
        // Ten icons in six slots: from the start, from the middle, and clamped at the end.
        let icons = vec![1; 10];
        assert_eq!(scroll_window(&icons, 6, 0), (0, 6, 4));
        assert_eq!(scroll_window(&icons, 6, 3), (3, 6, 4));
        assert_eq!(scroll_window(&icons, 6, 9), (4, 6, 4));
        // Everything fits: no scrolling.
        assert_eq!(scroll_window(&icons, 12, 5), (0, 10, 0));
        // Labelled buttons two slots wide: the last start keeps the row full.
        let labels = [2, 2, 1, 2, 2];
        assert_eq!(scroll_window(&labels, 5, 0), (0, 3, 2));
        assert_eq!(scroll_window(&labels, 5, 9), (2, 3, 2));
        // A button wider than the room still shows alone.
        assert_eq!(scroll_window(&[4, 4], 3, 0), (0, 1, 2));
        assert_eq!(scroll_window(&[], 3, 2), (0, 0, 0));
    }
}
