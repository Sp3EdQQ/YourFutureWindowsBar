//! Port of `src/dock/`: the dock's state (`state.ts`), its widget menu (`widget-menu.ts`) and its
//! view (`Dock.tsx`, in `view.rs`).

pub mod opposite;
pub mod secondary;
pub mod view;

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use crate::config::{self, WidgetInstance, WidgetPlace};
use crate::menu::{Menu, MenuItem, glyph, show_dock_menu, toggle_dock_menu};
use crate::ui::El;
use crate::ui::store::Store;
use crate::widgets::host::{Mounted, prune_widgets};
use crate::widgets::magnify::in_dock_group;
use crate::widgets::{edit_widget_settings, get_widget, settings_menu};

/// UI-only state shared by the dock and the gallery window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockUi {
    pub editing: bool,
    /// The dock has settled after starting: its first appearance fades and rises in.
    pub shown: bool,
    /// Auto-hide slid the dock off its edge (native/auto_hide.rs).
    pub auto_hidden: bool,
}

/// A widget being dragged to a new place, and the widget under it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetDrag {
    pub source: String,
    pub over: String,
    pub tile: bool,
}

thread_local! {
    pub static DOCK_UI: Store<DockUi> = Store::default();
    pub static WIDGET_DRAG: Store<WidgetDrag> = Store::default();
    static GALLERY_OPENER: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

pub fn dock_ui() -> DockUi {
    DOCK_UI.with(|s| s.value())
}

pub fn set_dock_ui(f: impl FnOnce(&mut DockUi)) {
    DOCK_UI.with(|s| s.update_if_changed(f));
}

pub fn widget_drag() -> WidgetDrag {
    WIDGET_DRAG.with(|s| s.get().clone())
}

pub const WIDGET_DRAG_PREFIX: &str = "widget:";

fn set_widget_drag(f: impl FnOnce(&mut WidgetDrag)) {
    WIDGET_DRAG.with(|s| s.update_if_changed(f));
}

/// The widget a drag carries: from its own node's id, or the tile drag in progress.
fn dragged_widget(source: &str, prefix: &str) -> Option<String> {
    // First: a tile's node may be unnamed (its id is not the widget's).
    let d = widget_drag();
    if prefix == WIDGET_DRAG_PREFIX && d.tile && !d.source.is_empty() {
        return Some(d.source);
    }
    let id = source.strip_prefix(prefix)?;
    config::get(|c| c.widgets.iter().any(|w| w.id == id)).then(|| id.to_string())
}

/// Drag props for a clickable tile in the dock (widgets/ui Tile): a drag only starts from the
/// pressed node, and a widget's tile takes the press, so without these the widget moved only
/// while the widgets window covered it (edit mode). The widget is the one whose slot is under
/// the pointer. A plain click stays a click: a press becomes a drag only past 4 px.
pub fn tile_drag_props(el: El) -> El {
    el.draggable()
        .on_drag_start(|at| {
            let ids: Vec<String> = config::get(|c| {
                c.widgets
                    .iter()
                    .map(|w| format!("{WIDGET_DRAG_PREFIX}{}", w.id))
                    .collect()
            });
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let hit = crate::native::dock_window::DockWindow::node_at(&refs, at.x, at.y)
                .and_then(|n| n.strip_prefix(WIDGET_DRAG_PREFIX).map(str::to_string));
            let Some(hit) = hit else { return };
            if config::get(|c| in_dock_group(&hit, &c.widgets)) {
                return;
            }
            set_widget_drag(|d| {
                d.source = hit;
                d.tile = true;
            });
        })
        .on_drag_end(|cancelled| {
            let d = widget_drag();
            set_widget_drag(|d| {
                d.source.clear();
                d.over.clear();
                d.tile = false;
            });
            if !cancelled && d.over.is_empty() && !d.source.is_empty() {
                drop_beside_targets(&d.source);
            }
        })
}

/// Drag-and-drop props for one widget in a reorderable list (the dock, or the gallery's with
/// its own prefix).
pub fn widget_drag_props(el: El, id: &str, prefix: &str) -> El {
    let (a, b, c, d) = (id.to_string(), id.to_string(), id.to_string(), id.to_string());
    let dock_drag = prefix == WIDGET_DRAG_PREFIX;
    let (p1, p2) = (prefix.to_string(), prefix.to_string());
    el.id(format!("{prefix}{id}"))
        .draggable()
        .drop_target()
        .on_drag_start(move |_| set_widget_drag(|w| w.source = a.clone()))
        .on_drag_enter(move |source| {
            if dragged_widget(source, &p1).is_some() {
                set_widget_drag(|w| w.over = b.clone());
            }
        })
        .on_drag_leave(move || {
            set_widget_drag(|w| {
                if w.over == c {
                    w.over.clear();
                }
            })
        })
        .on_drop(move |e| {
            if let Some(dragged) = dragged_widget(&e.source, &p2) {
                move_widget_to(&dragged, &d);
            }
        })
        .on_drag_end(move |cancelled| {
            let d = widget_drag();
            set_widget_drag(|w| {
                w.source.clear();
                w.over.clear();
            });
            if dock_drag && !cancelled && d.over.is_empty() && !d.source.is_empty() {
                drop_beside_targets(&d.source);
            }
        })
}

/// A widget dropped where no drop target of its window is: on a widget or a row of the other bar
/// (a drag stays in the window it started in), or on the empty part of a row of its own.
fn drop_beside_targets(id: &str) {
    use crate::native::dock_window::DockWindow;
    let p = crate::native::win32::cursor_pos();
    if DockWindow::bar_at(p).is_none() {
        return;
    }
    let ids: Vec<String> = config::get(|c| {
        c.widgets
            .iter()
            .filter(|w| w.id != id)
            .map(|w| format!("{WIDGET_DRAG_PREFIX}{}", w.id))
            .collect()
    });
    if let Some(target) = DockWindow::node_at_screen(&ids, p) {
        if let Some(target) = target.strip_prefix(WIDGET_DRAG_PREFIX) {
            move_widget_to(id, target);
        }
        return;
    }
    let rows = [
        ("dock-row:upper".to_string(), WidgetPlace::Upper),
        ("dock-row:second".to_string(), WidgetPlace::Second),
        ("dock-row:main".to_string(), WidgetPlace::Main),
    ];
    let ids: Vec<String> = rows.iter().map(|(r, _)| r.clone()).collect();
    if let Some(row) = DockWindow::node_at_screen(&ids, p)
        && let Some((_, place)) = rows.iter().find(|(r, _)| *r == row)
    {
        move_widget_to_place(id, *place);
    }
}

/// Drop-target props for an empty side of the full bar (`side:before` / `side:after` in
/// `WidgetDrag::over`).
pub fn side_drop_props(el: El, before: bool) -> El {
    let key = if before { "side:before" } else { "side:after" };
    el.drop_target()
        .on_drag_enter(move |source| {
            if dragged_widget(source, WIDGET_DRAG_PREFIX).is_some() {
                set_widget_drag(|w| w.over = key.to_string());
            }
        })
        .on_drag_leave(move || {
            set_widget_drag(|w| {
                if w.over == key {
                    w.over.clear();
                }
            })
        })
        .on_drop(move |e| {
            set_widget_drag(|w| {
                if w.over == key {
                    w.over.clear();
                }
            });
            if let Some(dragged) = dragged_widget(&e.source, WIDGET_DRAG_PREFIX) {
                move_widget_to_side(&dragged, before);
            }
        })
}

/// Puts widget `id` where `target_id` is: after it when moving right, before it when moving left,
/// in the target's row or bar. Start and Apps stay on the dock's own row.
pub fn move_widget_to(id: &str, target_id: &str) {
    if id == target_id {
        return;
    }
    let mut moved = false;
    config::update(|c| {
        let from = c.widgets.iter().position(|w| w.id == id);
        let to = c.widgets.iter().position(|w| w.id == target_id);
        if let (Some(from), Some(to)) = (from, to) {
            let place = if in_dock_group(target_id, &c.widgets) {
                WidgetPlace::Main
            } else {
                c.place_of(&c.widgets[to])
            };
            if place != WidgetPlace::Main && in_dock_group(id, &c.widgets) {
                return;
            }
            let mut item = c.widgets.remove(from);
            item.place = place;
            c.widgets.insert(to, item);
            moved = true;
        }
    });
    if moved {
        config::save_config();
    }
}

/// Which side of widget `id` the dragged one will land on, or None when it is not the drop target.
pub fn drop_side(id: &str) -> Option<&'static str> {
    let d = widget_drag();
    if d.source.is_empty() || d.over != id || d.source == id {
        return None;
    }
    config::get(|c| {
        let from = c.widgets.iter().position(|w| w.id == d.source)?;
        let to = c.widgets.iter().position(|w| w.id == id)?;
        Some(if from < to { "right" } else { "left" })
    })
}

pub fn add_widget(kind: &str) {
    let Some(def) = get_widget(kind) else { return };
    let id = config::new_instance_id(kind);
    let cfg = (def.default_config)();
    config::update(|c| {
        c.widgets.push(WidgetInstance {
            id,
            kind: kind.to_string(),
            config: cfg,
            place: WidgetPlace::Main,
        })
    });
    config::save_config();
}

/// Where widget `id` shows now (Start and Apps: always the dock's own row).
pub fn place_of(id: &str) -> WidgetPlace {
    config::get(|c| {
        if in_dock_group(id, &c.widgets) {
            return WidgetPlace::Main;
        }
        c.widgets
            .iter()
            .find(|w| w.id == id)
            .map(|w| c.place_of(w))
            .unwrap_or_default()
    })
}

/// Puts widget `id` on `place`, switching that row or bar on. On the second row or bar it goes
/// after the widgets already there; back on the dock's row it keeps its order among the rest.
pub fn move_widget_to_place(id: &str, place: WidgetPlace) {
    if place != WidgetPlace::Main && config::get(|c| in_dock_group(id, &c.widgets)) {
        return;
    }
    let mut changed = false;
    config::update(|c| {
        let Some(from) = c.widgets.iter().position(|w| w.id == id) else {
            return;
        };
        let switched = match place {
            WidgetPlace::Upper => !std::mem::replace(&mut c.two_rows, true),
            WidgetPlace::Second => !std::mem::replace(&mut c.second_bar, true),
            WidgetPlace::Main => false,
        };
        if c.widgets[from].place == place {
            changed = switched;
            return;
        }
        let mut item = c.widgets.remove(from);
        item.place = place;
        let last = c
            .widgets
            .iter()
            .rposition(|w| w.place == place && c.place_of(w) == place);
        let at = match (place, last) {
            (WidgetPlace::Main, _) | (_, None) => from,
            (_, Some(i)) => i + 1,
        };
        c.widgets.insert(at, item);
        changed = true;
    });
    if changed {
        config::save_config();
    }
}

pub fn remove_widget(id: &str) {
    let mut removed = false;
    config::update(|c| {
        if let Some(i) = c.widgets.iter().position(|w| w.id == id) {
            c.widgets.remove(i);
            removed = true;
        }
    });
    if !removed {
        return;
    }
    let keep: Vec<String> = config::get(|c| c.widgets.iter().map(|w| w.id.clone()).collect());
    prune_widgets(&keep);
    config::save_config();
}

/// What widgets keep in their config besides settings, by key, as the remove confirmation names it
/// (the to-do list's, the notes', the Apps widget's).
const WIDGET_DATA: [(&str, &str); 5] = [
    ("tasks", "zadania"),
    ("routines", "rutyny z seriami"),
    ("notes", "notatki"),
    ("dockPins", "przypięte aplikacje"),
    ("groups", "grupy aplikacji"),
];

/// A config value that holds nothing: what a key the widget starts without amounts to.
fn holds_nothing(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// The remove confirmation's subtitle: what goes with the widget. Its data by name, then its
/// settings when they differ from a new widget's.
fn removal_loss(instance: &WidgetInstance) -> String {
    let defaults = get_widget(&instance.kind)
        .map(|d| (d.default_config)())
        .unwrap_or_default();
    let mut lost: Vec<&str> = WIDGET_DATA
        .iter()
        .filter(|(key, _)| {
            instance
                .config
                .get(*key)
                .is_some_and(|v| !holds_nothing(v) && defaults.get(*key) != Some(v))
        })
        .map(|(_, name)| *name)
        .collect();
    let settings = instance.config.iter().any(|(key, v)| {
        !WIDGET_DATA.iter().any(|(k, _)| k == key) && defaults.get(key).map_or(!holds_nothing(v), |d| d != v)
    });
    if settings {
        lost.push("ustawienia");
    }
    match lost.split_last() {
        None => "Nic nie przepadnie: możesz go potem dodać ponownie.".to_string(),
        Some((last, [])) => format!("Jego {last} przepadną."),
        Some((last, rest)) => format!("Jego {} i {last} przepadną.", rest.join(", ")),
    }
}

/// The question asked before widget `id` goes: only its "Usuń widżet" removes it.
pub fn remove_question(id: &str) -> Option<Menu> {
    let instance = config::get(|c| c.widgets.iter().find(|w| w.id == id).cloned())?;
    let name = get_widget(&instance.kind).map_or_else(|| instance.kind.clone(), |d| d.name.to_string());
    let remove = {
        let id = id.to_string();
        MenuItem::new("Usuń widżet", move || remove_widget(&id))
            .icon("x")
            .danger()
    };
    Some(Menu {
        title: format!("Usunąć widżet „{name}”?"),
        subtitle: removal_loss(&instance),
        sections: vec![vec![remove, MenuItem::new("Anuluj", || {})]],
        id: Some(format!("remove-widget:{id}")),
        ..Default::default()
    })
}

/// Asks before removing widget `id`, since its settings and saved data go with it. `anchor`: the
/// dock node that asked (the edit badge), so a second press on it puts the question away.
pub fn confirm_remove_widget(id: &str, anchor: Option<&str>) {
    let Some(menu) = remove_question(id) else {
        return;
    };
    match anchor {
        Some(anchor) => toggle_dock_menu(menu, anchor, true),
        None => show_dock_menu(menu),
    }
}

/// The index of the next widget in `id`'s own row or bar, `delta` (-1 or 1) away.
fn neighbour(c: &config::DockConfig, id: &str, delta: i32) -> Option<(usize, usize)> {
    let index = c.widgets.iter().position(|w| w.id == id)?;
    let place = c.place_of(&c.widgets[index]);
    let same = |i: &usize| c.place_of(&c.widgets[*i]) == place;
    let target = if delta < 0 {
        (0..index).rev().find(same)
    } else {
        (index + 1..c.widgets.len()).find(same)
    }?;
    Some((index, target))
}

/// Moves widget `id` one place left (-1) or right (1) among the widgets of its row or bar.
pub fn move_widget(id: &str, delta: i32) {
    let mut moved = false;
    config::update(|c| {
        let Some((index, target)) = neighbour(c, id, delta) else {
            return;
        };
        let item = c.widgets.remove(index);
        c.widgets.insert(target, item);
        moved = true;
    });
    if moved {
        config::save_config();
    }
}

/// Puts widget `id` on one side of the Start + Apps group, right beside it (dropped on the empty
/// part of a side of the full bar). With no group, at the end.
pub fn move_widget_to_side(id: &str, before: bool) {
    let mut changed = false;
    config::update(|c| {
        let Some(from) = c.widgets.iter().position(|w| w.id == id) else {
            return;
        };
        let mut item = c.widgets.remove(from);
        let moved_row = item.place != WidgetPlace::Main;
        item.place = WidgetPlace::Main;
        let group: Vec<usize> = c
            .widgets
            .iter()
            .enumerate()
            .filter(|(_, w)| in_dock_group(&w.id, &c.widgets))
            .map(|(i, _)| i)
            .collect();
        let at = match (group.first(), group.last()) {
            (Some(&first), _) if before => first,
            (_, Some(&last)) => last + 1,
            _ => c.widgets.len(),
        };
        c.widgets.insert(at, item);
        changed = at != from || moved_row;
    });
    if changed {
        config::save_config();
    }
}

// ---------------------------------------------------------------- widget-menu.ts

/// main hands over how to open the widget gallery.
pub fn set_gallery_opener(open: impl Fn() + 'static) {
    GALLERY_OPENER.with(|g| *g.borrow_mut() = Some(Rc::new(open)));
}

pub fn open_gallery() {
    if let Some(open) = GALLERY_OPENER.with(|g| g.borrow().clone()) {
        open();
    }
}

/// Opens the gallery with this widget's settings popup.
pub fn open_widget_settings(id: &str) {
    edit_widget_settings(Some(id));
    open_gallery();
}

/// Right-click on a widget: its own actions first, then moving and removing it.
pub fn open_widget_menu(widget: &Mounted) {
    let own = widget.def.run_menu(&widget.state, &widget.ctx);
    let (options, more) = settings_menu(widget);
    let id = widget.instance_id.clone();
    let (has_left, has_right, grouped) = config::get(|c| {
        (
            neighbour(c, &id, -1).is_some(),
            neighbour(c, &id, 1).is_some(),
            in_dock_group(&id, &c.widgets),
        )
    });
    let mut placement = Vec::new();
    if has_left {
        let id = id.clone();
        placement.push(MenuItem::new("Przesuń w lewo", move || move_widget(&id, -1)).icon("chevron-left"));
    }
    if has_right {
        let id = id.clone();
        placement.push(MenuItem::new("Przesuń w prawo", move || move_widget(&id, 1)).icon("chevron-right"));
    }
    let mut rows = Vec::new();
    if !grouped {
        // Away from the screen edge, and back towards it.
        let (away, back) = match crate::services::taskbar_prefs::dock_edge() {
            crate::services::taskbar_prefs::Edge::Bottom => ("arrow-up", "arrow-down"),
            crate::services::taskbar_prefs::Edge::Top => ("arrow-down", "arrow-up"),
            crate::services::taskbar_prefs::Edge::Left => ("arrow-right", "arrow-left"),
            crate::services::taskbar_prefs::Edge::Right => ("arrow-left", "arrow-right"),
        };
        let place = place_of(&id);
        let item = |label: &str, to: WidgetPlace, icon: &str| {
            let id = id.clone();
            MenuItem::new(label, move || move_widget_to_place(&id, to)).icon(icon)
        };
        match place {
            WidgetPlace::Main => {
                rows.push(item("Przenieś na drugie piętro", WidgetPlace::Upper, away));
                rows.push(item("Przenieś na drugi pasek", WidgetPlace::Second, glyph::BAR));
            }
            WidgetPlace::Upper => {
                rows.push(item("Przenieś na pierwsze piętro", WidgetPlace::Main, back));
                rows.push(item("Przenieś na drugi pasek", WidgetPlace::Second, glyph::BAR));
            }
            WidgetPlace::Second => {
                rows.push(item("Przenieś na główny pasek", WidgetPlace::Main, glyph::BAR));
                rows.push(item(
                    "Przenieś na drugie piętro głównego paska",
                    WidgetPlace::Upper,
                    away,
                ));
            }
        }
    }
    let configure = if !widget.def.settings.is_empty() {
        let id = id.clone();
        let label = if more {
            "Ustawienia widżetu…"
        } else {
            "Wszystkie ustawienia widżetu…"
        };
        MenuItem::new(label, move || open_widget_settings(&id)).icon(glyph::SETTINGS)
    } else {
        MenuItem::new("Widżety i personalizacja…", open_gallery).icon(glyph::GRID)
    };
    let remove = {
        let id = id.clone();
        // Asks first: the menu turns into the question.
        MenuItem::new("Usuń z docka…", move || confirm_remove_widget(&id, None))
            .icon("x")
            .danger()
    };
    let mut sections = own;
    sections.extend(options);
    sections.push(placement);
    sections.push(rows);
    sections.push(vec![configure]);
    sections.push(vec![remove]);
    show_dock_menu(Menu {
        title: widget.def.name.to_string(),
        subtitle: widget.def.description.to_string(),
        sections,
        ..Default::default()
    });
}
