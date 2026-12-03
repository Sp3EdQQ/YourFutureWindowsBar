//! Port of `src/widgets/builtin/tray.tsx`: the notification area, the icons other apps put in the
//! system tray. Windows 11's own choice of icons shown on the taskbar stays in the bar (or all, or
//! none, as set); the rest sit behind the arrow, in the hidden-icons flyout. Icons drag into a new
//! order in the bar, behind the arrow (hidden) and out of the flyout onto the bar (shown).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::config;
use crate::menu::drag_ghost::{drag_ghost_ready, end_drag_ghost_soon, move_drag_ghost, start_drag_ghost};
use crate::menu::hover_tip::{TipSource, hover_tip_at, with_hover_tip};
use crate::menu::{
    Menu, MenuDrag, MenuItem, activate_dock_menu, fluent_glyph, grid_cell_rect, grid_icon_size, hide_tip,
    hold_dock_menu, menu_open, point_on_dock_menu, toggle_dock_menu, update_dock_menu,
};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::tray_host::IconButton;
use crate::native::win32::{cursor_pos, from_key, window_pid};
use crate::rt::{self, TimerId};
use crate::services::taskbar_host::{
    TrayIcon, acquire_taskbar_host, click_tray_icon, end_tray_popup, hover_tray_icon, owns_popup,
    set_tray_icon_promoted, tray_icons,
};
use crate::services::taskbar_prefs::{Edge, dock_vertical};
use crate::services::windows::{launch, pretty_name};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, Easing, El, Fit, Justify, MotionValues, Prop, Sides, StateStyle, image, pressable, view};
use crate::widgets::ui::{Tile, hit_reach};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const OVERFLOW_MENU: &str = "tray-overflow";

/// Moving icons between the taskbar and the hidden-icons flyout by dragging, as on Windows 11: the
/// drop writes IsPromoted in the icon's NotifyIconSettings subkey (set_tray_icon_promoted) and the
/// key's change notification moves it; nothing is kept here but the drag in progress.
#[derive(Clone, Debug, PartialEq)]
struct TrayDrag {
    /// The icon being dragged.
    key: String,
    over: bool,
    /// Where the gap is open in the row (among the icons without the dragged one); -1 none.
    slot: i64,
    /// Dropped on the row from the flyout: the gap and the copy stay until the registry shows it there.
    arriving: String,
    /// Dropped behind the arrow: it stays folded away, its gap closing, until the registry hides it.
    leaving: String,
}

impl Default for TrayDrag {
    fn default() -> Self {
        TrayDrag {
            key: String::new(),
            over: false,
            slot: -1,
            arriving: String::new(),
            leaving: String::new(),
        }
    }
}

/// What a drag needs of the tray it may land in: its icons in order and how to place one there.
struct Placer {
    row: String,
    arrow: String,
    instance: String,
    /// The row's icons as shown.
    inline: Vec<TrayIcon>,
    ctx: Ctx,
}

/// The node id of an icon's button in the tray `instance` (found on screen by drags).
fn button_id(instance: &str, icon: &TrayIcon) -> String {
    format!("tray-btn:{instance}:{}", icon.key)
}

impl Placer {
    fn button_id(&self, icon: &TrayIcon) -> String {
        button_id(&self.instance, icon)
    }

    /// Saves `icon` at `slot` (0..n among the inline icons without it).
    fn commit(&self, icon: &TrayIcon, slot: i64) {
        let mut ids: Vec<String> = self.inline.iter().filter(|i| i.key != icon.key).map(order_id).collect();
        let at = slot.clamp(0, ids.len() as i64) as usize;
        ids.insert(at, order_id(icon));
        // Icons not shown now keep their remembered place for when they come back.
        let old: Vec<String> = serde_json::from_value(self.ctx.get("order")).unwrap_or_default();
        let rest: Vec<String> = old.into_iter().filter(|k| !ids.contains(k)).collect();
        ids.extend(rest);
        ids.truncate(200);
        self.ctx.set("order", json!(ids));
    }
}

/// The registry answers a drop within this; past it the drop is taken as refused and undone.
const SETTLE_MS: u64 = 1500;
/// The room an icon will land in opens under the pointer, as the taskbar's icons make room.
const GAP_MS: f32 = 160.0;

thread_local! {
    /// The icons the open flyout shows; it is refreshed only when this changes (no render loop).
    static SHOWN_OVERFLOW: RefCell<String> = const { RefCell::new(String::new()) };
    static TRAY_DRAG: Store<TrayDrag> = Store::default();
    static SETTLE_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    static LEFT_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The flyout was opened by an icon dragged over the arrow: it gets the focus after the drop.
    static OPENED_BY_DRAG: Cell<bool> = const { Cell::new(false) };
    static DRAG_OPEN_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    /// Centres of the row's buttons along the dock when the drag reached the row (layout before the gap opens).
    static CENTERS: RefCell<Option<Vec<i32>>> = const { RefCell::new(None) };
    /// Each tray's placer, by its arrow's node id (the flyout's drag finds its tray by that).
    static PLACERS: RefCell<HashMap<String, Rc<Placer>>> = RefCell::new(HashMap::new());
}

fn tray_drag() -> TrayDrag {
    TRAY_DRAG.with(|s| s.get().clone())
}

fn set_tray_drag(f: impl FnOnce(&mut TrayDrag)) {
    TRAY_DRAG.with(|s| s.update_if_changed(f));
}

fn end_placement() {
    CENTERS.with(|c| *c.borrow_mut() = None);
    set_tray_drag(|d| d.slot = -1);
}

/// The drop has landed: gap closed, copy gone, every icon drawn as it is.
fn settle() {
    SETTLE_TIMER.with(rt::clear_slot);
    set_tray_drag(|d| {
        d.arriving.clear();
        d.leaving.clear();
    });
    end_placement();
    end_drag_ghost_soon();
}

/// The icon left the row: done once its gap has finished closing, so the row only ever shrinks smoothly.
fn settle_left() {
    if tray_drag().leaving.is_empty() {
        return;
    }
    SETTLE_TIMER.with(rt::clear_slot);
    let since = LEFT_AT
        .with(Cell::get)
        .map_or(u64::MAX, |t| t.elapsed().as_millis() as u64);
    let t = rt::set_timeout(180u64.saturating_sub(since), settle);
    SETTLE_TIMER.with(|s| s.set(Some(t)));
}

fn settle_later() {
    LEFT_AT.with(|l| l.set(Some(Instant::now())));
    SETTLE_TIMER.with(rt::clear_slot);
    let t = rt::set_timeout(SETTLE_MS, settle);
    SETTLE_TIMER.with(|s| s.set(Some(t)));
}

/// The slot under the pointer in `placer`'s row (-1 off the row), for the dragged icon (key).
fn slot_at(placer: &Placer, dragged: &str) -> i64 {
    if !DockWindow::pointer_on(&placer.row) {
        return -1;
    }
    let centers = CENTERS.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| {
                placer
                    .inline
                    .iter()
                    .filter(|i| i.key != dragged)
                    .map(|i| DockWindow::node_center(&placer.button_id(i)).unwrap_or(0))
                    .collect()
            })
            .clone()
    });
    let at = DockWindow::along(
        Some(cursor_pos()),
        Area {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        },
    );
    centers.iter().filter(|&&c| c < at).count() as i64
}

fn gap(closing: bool) -> El {
    view().key("tray-gap").motion_from(MotionValues::new().width(0)).s(|s| {
        s.w(if closing { 0 } else { 30 })
            .h(36)
            .shrink(0)
            .transition(Prop::Width, GAP_MS, Easing::EaseOut)
    })
}

/// Tray icons follow the icon size setting (18 px at 100%).
fn tray_icon_size() -> f32 {
    let k = (config::get(|c| c.icon_scale) / 100.0).clamp(0.7, 1.3);
    ((18.0 * k / 2.0).round() * 2.0) as f32
}

/// The dock keeps the tray's order, by an id that survives the app restarting: the icon's GUID,
/// else its executable and uID (what Windows itself identifies the icon by).
fn order_id(icon: &TrayIcon) -> String {
    if icon.guid.is_empty() {
        format!("{}|{}", icon.exe.to_lowercase(), icon.uid)
    } else {
        icon.guid.to_lowercase()
    }
}

fn apply_order(icons: Vec<TrayIcon>, order: &[String]) -> Vec<TrayIcon> {
    if order.is_empty() {
        return icons;
    }
    let rank = |i: &TrayIcon| order.iter().position(|o| *o == order_id(i));
    let mut known: Vec<TrayIcon> = icons.iter().filter(|i| rank(i).is_some()).cloned().collect();
    known.sort_by_key(|i| rank(i));
    let mut next = known.into_iter();
    icons
        .into_iter()
        .map(|i| {
            if rank(&i).is_some() {
                next.next().unwrap_or(i)
            } else {
                i
            }
        })
        .collect()
}

/// The tooltip lines Windows shows for an icon: its tip text, one line per line.
fn tip_lines(icon: &TrayIcon) -> Vec<String> {
    icon.tip.split('\n').map(|l| l.trim().to_string()).collect()
}

fn tip_source(icon: &TrayIcon) -> TipSource {
    let key = icon.key.clone();
    // Read live, so the tip follows the app's changes while it is up.
    Rc::new(move || {
        tray_icons()
            .iter()
            .find(|i| i.key == key)
            .map(tip_lines)
            .unwrap_or_default()
    })
}

fn label(icon: &TrayIcon) -> String {
    let first = icon.tip.split('\n').next().unwrap_or("").trim().to_string();
    if !first.is_empty() {
        first
    } else if !icon.exe.is_empty() {
        pretty_name(&icon.exe)
    } else {
        "Ikona".into()
    }
}

/// The drag of an icon in the bar: lifted under the pointer (its copy), the gap following the
/// pointer along the row; dropped on the arrow (or the flyout it opened) it goes behind it, in the
/// row it takes the place shown, anywhere else it goes back.
fn bar_drag(el: El, icon: &TrayIcon, placer: Option<Rc<Placer>>) -> El {
    let (i1, i2, i3) = (icon.clone(), icon.clone(), icon.clone());
    let (p1, p2, p3) = (placer.clone(), placer.clone(), placer);
    el.draggable()
        .on_drag_start(move |_| {
            hide_tip();
            end_tray_popup();
            settle();
            let slot = p1
                .as_ref()
                .and_then(|p| p.inline.iter().position(|i| i.key == i1.key))
                .map_or(-1, |s| s as i64);
            // Its gap starts where it is: once the copy is up, the icon folds as the gap opens.
            set_tray_drag(|d| {
                d.key = i1.key.clone();
                if p1.is_some() {
                    d.slot = slot;
                }
            });
            // The copy shows exactly over the icon; the icon goes only once it is up.
            let rect = p1
                .as_ref()
                .and_then(|p| DockWindow::node_screen_rect(&p.button_id(&i1)));
            start_drag_ghost(i1.image.as_ref().map(|i| i.0.clone()), tray_icon_size(), rect);
        })
        .on_drag_move(move |_| {
            move_drag_ghost();
            let Some(p) = &p2 else { return };
            if !drag_ghost_ready() {
                return;
            }
            // Off the row the gap stays where the icon was: the row keeps its length all along the
            // drag, so the dock never shrinks and grows back under it.
            let mut slot = slot_at(p, &i2.key);
            if slot < 0 {
                slot = p.inline.iter().position(|i| i.key == i2.key).map_or(-1, |s| s as i64);
            }
            if slot != tray_drag().slot {
                set_tray_drag(|d| d.slot = slot);
            }
        })
        .on_drag_end(move |cancelled| {
            DRAG_OPEN_TIMER.with(rt::clear_slot);
            let d = tray_drag();
            let (key, slot) = (d.key, d.slot);
            // Released on the arrow, or over the flyout it opened (a window of its own: no drop
            // reaches the dock from there): the icon goes behind the arrow, staying folded away
            // until the registry change takes it out. Released in the row: it takes the place
            // shown, in the same render that closes the gap. Anywhere else: back where it was.
            let (x, y) = cursor_pos();
            let hide = p3.as_ref().is_some_and(|p| DockWindow::pointer_on(&p.arrow))
                || point_on_dock_menu(OVERFLOW_MENU, x, y);
            // Every state change of the drop is made before the drag's own is cleared.
            if !key.is_empty() && !cancelled && hide {
                set_tray_drag(|d| {
                    d.leaving = key.clone();
                    d.key.clear();
                    d.over = false;
                });
                settle_later();
                end_drag_ghost_soon();
                set_tray_icon_promoted(&i3, false);
            } else {
                if let Some(p) = &p3
                    && !key.is_empty()
                    && !cancelled
                    && slot >= 0
                    && DockWindow::pointer_on(&p.row)
                {
                    p.commit(&i3, slot);
                }
                set_tray_drag(|d| {
                    d.key.clear();
                    d.over = false;
                });
                end_placement();
                end_drag_ghost_soon();
            }
            if OPENED_BY_DRAG.with(|o| o.replace(false)) {
                activate_dock_menu(OVERFLOW_MENU);
            }
        })
}

fn tray_button(icon: &TrayIcon, id: Option<String>, preview: bool, movable: bool, placer: Option<Rc<Placer>>) -> El {
    let vertical = dock_vertical() && !preview;
    // A version-4 icon without NIF_SHOWTIP draws its own popup (NIN_POPUPOPEN): no standard tooltip.
    let popup = owns_popup(icon);
    let (i1, i2, i3) = (icon.clone(), icon.clone(), icon.clone());
    let on_click: Rc<dyn Fn()> = Rc::new(move || {
        hide_tip();
        click_tray_icon(&i1, IconButton::Left);
    });
    let on_context: Rc<dyn Fn()> = Rc::new(move || {
        hide_tip();
        click_tray_icon(&i2, IconButton::Right);
    });
    let on_hover: Option<Rc<dyn Fn(bool)>> =
        (!preview).then(|| Rc::new(move |h| hover_tray_icon(&i3, h && tray_drag().key.is_empty())) as Rc<dyn Fn(bool)>);
    let size = tray_icon_size();
    let d = tray_drag();
    let leaving = d.leaving == icon.key;
    // Lifted once its copy is up over it: folded away while the gap shows where it goes.
    let lifted = leaving || (d.key == icon.key && drag_ghost_ready() && d.slot >= 0);
    let (c, m) = (on_click.clone(), on_context.clone());
    let mut reach = hit_reach(
        if vertical { 30.0 } else { 36.0 },
        Some(on_click),
        Some(on_context),
        on_hover.clone(),
    );
    let mut el = pressable().on_click(move || c()).on_context_menu(move |_| m()).s(|s| {
        // Stacked in a side-edge column: as wide as before, shorter along the column. Lifted
        // out while dragged: it folds as the gap opens (same duration and easing), so the
        // row's length never changes; back at full width at once on the drop.
        let s = s
            .relative()
            .w(if lifted { 0 } else { 30 })
            .h(if vertical { 28 } else { 36 })
            .radius(7)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(crate::ui::Cursor::Pointer)
            .shrink(0)
            .clip()
            // Folded away it draws nothing: at zero width its hover and press backgrounds
            // still left a 1 px line where it was.
            .opacity(if lifted { 0.0 } else { 1.0 })
            // As the taskbar's notification icons: hovered, a light plate behind the icon.
            .transition(Prop::Background, 120.0, Easing::EaseOut)
            .hover(StateStyle::new().bg("rgba(var(--ink),0.07)"));
        if lifted {
            s.transition(Prop::Width, GAP_MS, Easing::EaseOut)
        } else {
            s
        }
    });
    if movable {
        el = bar_drag(el, icon, placer.clone());
        reach = reach.map(|r| bar_drag(r, icon, placer.clone()));
    }
    el = el.child(reach);
    if let Some(id) = id {
        el = el.id(id);
    }
    if let Some(h) = on_hover {
        el = el.on_hover(move |x| h(x));
    }
    if let Some(img) = &icon.image {
        el = el.child(image(img.0.clone(), size, size, Fit::Contain).s(|s| s.radius(0)));
    }
    // The app's own tip text, shown by the taskbar on hover.
    with_hover_tip(
        el,
        &format!("tip:tray:{}", icon.key),
        tip_source(icon),
        preview || popup,
        true,
    )
}

/// The overflow arrow's Fluent glyph per dock edge: ChevronUp, ChevronDown, ChevronRight, ChevronLeft.
fn arrow_glyph(preview: bool) -> u32 {
    if preview {
        return 0xe70e;
    }
    match crate::dock::view::render_edge() {
        Edge::Bottom => 0xe70e,
        Edge::Top => 0xe70d,
        Edge::Left => 0xe76c,
        Edge::Right => 0xe76b,
    }
}

fn overflow_key(icons: &[TrayIcon], zones: &[String]) -> String {
    icons
        .iter()
        .map(|i| format!("{}\u{1}{}\u{1}{}\u{1}{}", i.key, i.tip, i.show_tip, i.version))
        .collect::<Vec<_>>()
        .join("\u{2}")
        + "\u{3}"
        + &zones.join("\u{1}")
}

/// The drag of an icon out of the flyout: released on its tray in the bar, it shows on the taskbar.
fn flyout_drag(icon: &TrayIcon, index: usize, zones: &[String]) -> Option<MenuDrag> {
    let arrow = zones.first()?.clone();
    let zones = zones.to_vec();
    let (i1, i2, i3) = (icon.clone(), icon.clone(), icon.clone());
    let a2 = arrow.clone();
    let placer = move |a: &str| PLACERS.with(|p| p.borrow().get(a).cloned());
    Some(MenuDrag {
        start: Some(Rc::new(move || {
            hide_tip();
            end_tray_popup();
            settle();
            set_tray_drag(|d| d.key = i1.key.clone());
            // Lifted from its cell: the copy starts exactly over it, at the size the flyout draws it.
            start_drag_ghost(
                i1.image.as_ref().map(|i| i.0.clone()),
                grid_icon_size(OVERFLOW_MENU),
                grid_cell_rect(OVERFLOW_MENU, index),
            );
        })),
        moved: Some(Rc::new(move || {
            move_drag_ghost();
            if !drag_ghost_ready() {
                return;
            }
            let slot = placer(&arrow).map_or(-1, |p| slot_at(&p, &i2.key));
            if slot != tray_drag().slot {
                set_tray_drag(|d| d.slot = slot);
            }
        })),
        end: Rc::new(move |cancelled| {
            let p = placer(&a2);
            set_tray_drag(|d| d.key.clear());
            let Some(p) = p.filter(|_| !cancelled && zones.iter().any(|z| DockWindow::pointer_on(z))) else {
                end_placement();
                end_drag_ghost_soon();
                return;
            };
            // Its place in the row first, so it shows up there once the registry says it shows.
            // Till then the gap stays open and the copy waits in it (settled by the view).
            let current = tray_drag().slot;
            let slot = if current >= 0 { current } else { p.inline.len() as i64 };
            set_tray_drag(|d| {
                d.slot = slot;
                d.arriving = i3.key.clone();
            });
            settle_later();
            p.commit(&i3, slot);
            set_tray_icon_promoted(&i3, true);
        }),
    })
}

/// The same flyout as Windows: a grid of small icons that stays open while you click, so an app
/// that opens on a double click gets both clicks. `zones`: the dock nodes of this tray (the arrow
/// and the icon row) where an icon dragged out of it lands on the taskbar; none when icons cannot
/// be moved. Every open and refresh of the flyout is built here, so it stays compact throughout.
fn overflow_spec(icons: &[TrayIcon], zones: &[String]) -> Menu {
    let items = icons
        .iter()
        .enumerate()
        .map(|(index, icon)| {
            let (a, b, c, d) = (icon.clone(), icon.clone(), icon.clone(), icon.clone());
            MenuItem::new(&label(icon), move || {
                hide_tip();
                click_tray_icon(&a, IconButton::Left);
            })
            .image(icon.image.as_ref().map(|i| i.0.clone()))
            .on_double_select(move || click_tray_icon(&b, IconButton::Double))
            .on_context_menu(move || {
                hide_tip();
                hold_dock_menu(window_pid(from_key(c.hwnd)));
                click_tray_icon(&c, IconButton::Right);
            })
            // Each icon in the flyout has its popup, as in Windows' overflow: the app's own one or
            // the standard tooltip with its tip text, above the icon.
            .on_hover(move |hovered| {
                if owns_popup(&d) {
                    hover_tray_icon(&d, hovered);
                    return;
                }
                hover_tip_at(
                    &format!("tip:tray-overflow:{}", d.key),
                    tip_source(&d),
                    hovered,
                    Some(Rc::new(move || grid_cell_rect(OVERFLOW_MENU, index))),
                );
            })
            .drag(flyout_drag(icon, index, zones))
        })
        .collect();
    Menu {
        id: Some(OVERFLOW_MENU.into()),
        title: "Ukryte ikony".into(),
        grid: true,
        // 16 px icons in 32 px cells, the size Windows' own hidden-icons flyout draws them at.
        small_icons: true,
        sections: vec![items],
        ..Default::default()
    }
}

/// The row's buttons, with the gap where a dragged icon will land (slot among the others).
fn row_children(
    inline: &[TrayIcon],
    instance: Option<&str>,
    preview: bool,
    movable: bool,
    placer: Option<Rc<Placer>>,
) -> Vec<El> {
    let d = tray_drag();
    // An icon dropped from the flyout is drawn in its place in the same render the gap goes.
    let arrived = !d.arriving.is_empty() && inline.iter().any(|i| i.key == d.arriving);
    // While a drag starts the copy is not up yet: no gap (the icon is still drawn in its place).
    let held = !d.arriving.is_empty() || !d.leaving.is_empty() || drag_ghost_ready();
    let slot = if movable && held && d.slot >= 0 && !arrived {
        d.slot
    } else {
        -1
    };
    let closing = !d.leaving.is_empty();
    let mut out = Vec::new();
    let mut n = 0;
    for icon in inline {
        // The dragged (or leaving) icon stays in the list, folded, so its drag goes on; it is not a slot.
        if icon.key != d.key && icon.key != d.leaving {
            if n == slot {
                out.push(gap(closing));
            }
            n += 1;
        }
        let id = instance.map(|i| button_id(i, icon));
        out.push(tray_button(icon, id, preview, movable, placer.clone()).key(icon.key.clone()));
    }
    if slot >= n {
        out.push(gap(closing));
    }
    out
}

/// A bar icon held over the arrow opens the flyout; dropped there it goes behind it (IsPromoted
/// 0), as on Windows 11.
fn arrow_drop(el: El, overflow: Vec<TrayIcon>, zones: Vec<String>, arrow: String) -> El {
    el.drop_target()
        .on_drag_enter(move |_| {
            if tray_drag().key.is_empty() {
                return;
            }
            set_tray_drag(|d| d.over = true);
            // Held over the arrow, the flyout opens to take it, as on Windows 11. Not activated:
            // the focus moving to it would cancel the drag.
            DRAG_OPEN_TIMER.with(rt::clear_slot);
            let (overflow, zones, arrow) = (overflow.clone(), zones.clone(), arrow.clone());
            let t = rt::set_timeout(400, move || {
                DRAG_OPEN_TIMER.with(|t| t.set(None));
                let d = tray_drag();
                if d.key.is_empty() || !d.over || menu_open() || overflow.is_empty() {
                    return;
                }
                OPENED_BY_DRAG.with(|o| o.set(true));
                SHOWN_OVERFLOW.with(|s| *s.borrow_mut() = overflow_key(&overflow, &zones));
                toggle_dock_menu(overflow_spec(&overflow, &zones), &arrow, false);
            });
            DRAG_OPEN_TIMER.with(|d| d.set(Some(t)));
        })
        .on_drag_leave(|| {
            set_tray_drag(|d| d.over = false);
            DRAG_OPEN_TIMER.with(rt::clear_slot);
        })
        // The dragged button's on_drag_end hides it (it sees the pointer on the arrow), keeping it
        // folded until the registry change lands; this only ends the hover state.
        .on_drop(|_| {
            DRAG_OPEN_TIMER.with(rt::clear_slot);
            set_tray_drag(|d| d.over = false);
        })
}

fn view_tray(ctx: &Ctx, preview: bool) -> El {
    let vertical = dock_vertical() && !preview;
    let icons: Vec<TrayIcon> = tray_icons()
        .into_iter()
        .filter(|i| !i.hidden && i.image.is_some())
        .collect();
    let mode = ctx.get_str("inline");
    let order: Vec<String> = serde_json::from_value(ctx.get("order")).unwrap_or_default();
    let shown: Vec<TrayIcon> = match mode.as_str() {
        "all" => icons.clone(),
        "none" => Vec::new(),
        _ => icons.iter().filter(|i| i.promoted).cloned().collect(),
    };
    let inline = apply_order(shown, &order);
    let overflow: Vec<TrayIcon> = icons
        .iter()
        .filter(|i| !inline.iter().any(|x| x.key == i.key))
        .cloned()
        .collect();
    let d = tray_drag();
    // A drop the registry has now applied: the icon is where it landed, so the gap and the copy go.
    if !d.arriving.is_empty() && inline.iter().any(|i| i.key == d.arriving) {
        rt::set_timeout(0, settle);
    }
    if !d.leaving.is_empty() && !inline.iter().any(|i| i.key == d.leaving) {
        rt::set_timeout(0, settle_left);
    }
    let arrow = format!("tray-overflow:{}", ctx.instance_id());
    let row_id = format!("tray-icons:{}", ctx.instance_id());
    // Moving icons only means something while Windows' own choice decides what shows.
    let movable = mode == "promoted" && !preview;
    let zones: Vec<String> = if movable {
        vec![arrow.clone(), row_id.clone()]
    } else {
        Vec::new()
    };
    let placer = movable.then(|| {
        Rc::new(Placer {
            row: row_id.clone(),
            arrow: arrow.clone(),
            instance: ctx.instance_id().to_string(),
            inline: inline.clone(),
            ctx: ctx.clone(),
        })
    });
    if let Some(p) = &placer {
        PLACERS.with(|m| m.borrow_mut().insert(arrow.clone(), p.clone()));
    }
    // An open flyout follows the icons: one whose app quit leaves it at once, as on the taskbar.
    // Only when the hidden icons really changed: updating the menu re-renders this.
    let key = overflow_key(&overflow, &zones);
    if !preview && SHOWN_OVERFLOW.with(|s| *s.borrow() != key) {
        SHOWN_OVERFLOW.with(|s| *s.borrow_mut() = key);
        let next = (!overflow.is_empty()).then(|| overflow_spec(&overflow, &zones));
        rt::set_timeout(0, move || update_dock_menu(OVERFLOW_MENU, next));
    }
    let has_overflow = !overflow.is_empty();
    let anchor = arrow.clone();
    let hidden = overflow.clone();
    let z = zones.clone();
    let arrow_button = pressable()
        .on_click(move || {
            if hidden.is_empty() {
                return;
            }
            SHOWN_OVERFLOW.with(|s| *s.borrow_mut() = overflow_key(&hidden, &z));
            // A second press of the arrow puts the flyout away, as on the taskbar.
            toggle_dock_menu(overflow_spec(&hidden, &z), &anchor, true);
        })
        .s(|s| {
            let s = s
                .w(if vertical { 30 } else { 26 })
                .h(if vertical { 24 } else { 36 })
                .radius(7)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(if has_overflow {
                    crate::ui::Cursor::Pointer
                } else {
                    crate::ui::Cursor::Default
                })
                .shrink(0)
                .opacity(if has_overflow || !d.key.is_empty() { 1.0 } else { 0.35 })
                .hover(StateStyle::new().bg("rgba(var(--ink),0.07)"));
            if d.over { s.bg("rgba(var(--ink),0.12)") } else { s }
        })
        // The taskbar's "Pokaż ukryte ikony" arrow, pointing to where the flyout opens.
        .child(fluent_glyph(arrow_glyph(preview), 12.0, ui::TEXT));
    let arrow_button = if movable {
        arrow_drop(arrow_button, overflow.clone(), zones.clone(), arrow.clone())
    } else {
        arrow_button
    };
    let arrow_button = if preview { arrow_button } else { arrow_button.id(arrow) };
    let mut row = view().s(|s| {
        let s = if vertical { s.column() } else { s.row() };
        s.align(Align::Center).gap(0)
    });
    if !preview {
        row = row.id(row_id);
    }
    if !inline.is_empty() || (movable && d.slot >= 0) {
        let instance = (!preview).then(|| ctx.instance_id());
        row = row.children(row_children(&inline, instance, preview, movable, placer));
    }
    Tile::new()
        .padding(Sides::x(4.0))
        .gap(0)
        .side_full()
        .preview(preview)
        .child(arrow_button)
        .child(row)
        .build()
}

fn default_config() -> Map<String, Value> {
    json!({ "inline": "promoted", "order": [] })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "tray",
            name: "Zasobnik systemowy",
            description: "Ikony aplikacji działających w tle. Strzałka pokazuje ukryte.",
            category: Category::System,
        },
        |ctx| {
            ctx.hold(acquire_taskbar_host());
        },
        |_, ctx, preview| view_tray(ctx, preview),
    )
    .config(default_config)
    .side_form_full()
    .settings(vec![
        Setting::choice(
            "inline",
            "Ikony na pasku",
            &[("promoted", "Jak w Windows"), ("all", "Wszystkie"), ("none", "Brak")],
        )
        .describe("Które ikony są widoczne; reszta jest za strzałką."),
    ])
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Ustawienia paska zadań", || launch("ms-settings:taskbar")).icon("settings"),
        ]]
    })
}
