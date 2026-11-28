//! Port of `src/gallery/`: the widgets and settings window (`Gallery.tsx`), the taskbar settings
//! page (`Settings.tsx`, in settings.rs) and a widget's settings dialog (`WidgetSettings.tsx`,
//! in widget_settings.rs). The window opens from the bar menu, a widget's menu or a second
//! launch; while it is open the dock is in edit mode.

pub mod settings;
pub mod themes;
pub mod widget_settings;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crate::config::{self, WidgetInstance, WidgetPlace};
use crate::dock::{
    add_widget, drop_side, move_widget, place_of, remove_widget, set_dock_ui, widget_drag, widget_drag_props,
};
use crate::theme::ui;
use crate::ui::color::Color;
use crate::ui::lucide::{icon, icon_shapes};
use crate::ui::svg as s;
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{
    Align, Cursor, El, Justify, Sides, StateStyle, TextTransform, Transform, column, label, pct, pressable, row,
    scroll, view,
};
use crate::widgets::host::{dispose_widget, mount_widget};
use crate::widgets::{Category, Definition, all_widgets, edit_widget_settings};

pub const GALLERY_TITLE: &str = "WindowsBar – widżety i ustawienia";
pub const PREVIEW_PREFIX: &str = "preview:";
/// The window's solid fill: what dark Mica under the old 72 % tint looked like.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Settings,
    Themes,
    Widgets,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GalleryState {
    page: Page,
    /// None: all categories.
    category: Option<Category>,
}

const CATEGORIES: [Category; 6] = [
    Category::Clock,
    Category::Apps,
    Category::System,
    Category::Media,
    Category::Finance,
    Category::Productivity,
];

thread_local! {
    static GALLERY: Cell<GalleryState> = const { Cell::new(GalleryState { page: Page::Widgets, category: None }) };
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
    /// Each type's preview instance, made once.
    static PREVIEWS: RefCell<HashMap<&'static str, WidgetInstance>> = RefCell::new(HashMap::new());
}

fn gallery() -> GalleryState {
    GALLERY.with(Cell::get)
}

fn set_gallery(f: impl FnOnce(&mut GalleryState)) {
    GALLERY.with(|g| {
        let mut v = g.get();
        f(&mut v);
        g.set(v);
    });
    if let Some(w) = gallery_window() {
        w.invalidate();
    }
}

/// Which page the gallery window shows (opened on one or the other).
pub fn set_gallery_page(page: Page) {
    set_gallery(|g| g.page = page);
}

/// The gallery window while it is open.
pub fn gallery_window() -> Option<Window> {
    WINDOW.with(|w| w.borrow().clone()).filter(Window::is_open)
}

/// Opens the gallery on `page` (or brings it to the front, switched to that page).
pub fn open_gallery(page: Page) {
    set_gallery_page(page);
    if let Some(w) = gallery_window() {
        w.show_and_activate();
        return;
    }
    set_dock_ui(|u| u.editing = true);
    // 980 × 660 logical px, centred on the screen under the pointer.
    let (px, py) = crate::native::win32::cursor_pos();
    let (_, work, scale) = crate::native::win32::monitor_at(px, py);
    let (w, h) = ((980.0 * scale).round() as i32, (660.0 * scale).round() as i32);
    let options = WindowOptions {
        title: GALLERY_TITLE.into(),
        x: work.left + (work.width() - w).max(0) / 2,
        y: work.top + (work.height() - h).max(0) / 2,
        width: w.min(work.width()),
        height: h.min(work.height()),
        custom_frame: true,
        min_width: 720,
        min_height: 480,
        // Cleared to nothing: the acrylic backdrop shows through the translucent surfaces.
        clear: Color::TRANSPARENT,
        acrylic: true,
        visible: true,
        ..Default::default()
    };
    match open(options, gallery_view) {
        Ok(window) => {
            window.on_closed(|| {
                WINDOW.with(|w| *w.borrow_mut() = None);
                edit_widget_settings(None);
                set_dock_ui(|u| u.editing = false);
                for def in all_widgets() {
                    dispose_widget(&format!("{PREVIEW_PREFIX}{}", def.kind));
                }
            });
            window.show_and_activate();
            WINDOW.with(|w| *w.borrow_mut() = Some(window));
        }
        Err(error) => {
            elog!("[gallery] window: {error}");
            set_dock_ui(|u| u.editing = false);
        }
    }
}

/// Closes the gallery window if it is open.
pub fn close_gallery() {
    if let Some(w) = gallery_window() {
        w.close();
    }
}

/// A small button: a label, a Lucide icon or outline shapes.
enum ChipIcon {
    Name(&'static str),
    Shapes(Vec<s::Shape>),
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Plain,
    Primary,
    Danger,
}

fn chip(text: Option<String>, chip_icon: Option<ChipIcon>, tone: Tone, on_click: impl Fn() + 'static) -> El {
    // Primary is a solid green with white text, not the theme's accent: a light accent under the
    // theme's light text left "Dodaj" unreadable.
    let bg = match tone {
        Tone::Primary => "#238636",
        Tone::Danger => "rgba(255,69,58,0.16)",
        Tone::Plain => "rgba(var(--ink),0.07)",
    };
    let fg = match tone {
        Tone::Primary => "#ffffff",
        Tone::Danger => ui::DANGER,
        Tone::Plain => ui::TEXT,
    };
    let hover = match tone {
        Tone::Primary => "#2ea043",
        _ => "rgba(var(--ink),0.12)",
    };
    let has_icon = chip_icon.is_some();
    let content = match chip_icon {
        Some(ChipIcon::Name(name)) => icon(name, 14.0, fg, 2.4),
        Some(ChipIcon::Shapes(shapes)) => icon_shapes(shapes, 14.0, fg, 2.2),
        None => label(text.unwrap_or_default(), 12, fg).s(|s| s.weight(600).nowrap()),
    };
    pressable()
        .on_click(on_click)
        .s(|s| {
            let s = if has_icon {
                s.padding(5)
            } else {
                s.padding(Sides::from((5.0, 10.0)))
            };
            s.radius(8)
                .bg(bg)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg(hover))
                .active(StateStyle::new().transform(Transform::scale(0.96)))
        })
        .child(content)
}

fn sidebar_item(
    text: &str,
    count: Option<usize>,
    item_icon: Option<&str>,
    active: bool,
    on_click: impl Fn() + 'static,
) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.direction(crate::ui::Dir::Row)
                .align(Align::Center)
                .padding(Sides::from((7.0, 10.0)))
                .radius(8)
                .bg(if active {
                    "rgba(var(--ink),0.10)"
                } else {
                    "rgba(0,0,0,0)"
                })
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg(if active {
                    "rgba(var(--ink),0.12)"
                } else {
                    "rgba(var(--ink),0.05)"
                }))
        })
        .child(item_icon.map(|n| {
            view()
                .s(|s| s.margin(Sides::all(0.0).right(8.0)))
                .child(icon(n, 15.0, ui::TEXT, 2.0))
        }))
        .child(label(text, 13, ui::TEXT).s(|s| s.weight(if active { 600 } else { 500 }).flex(1).nowrap()))
        .child(count.map(|n| label(n.to_string(), 11, if active { "#ffffffcc" } else { ui::MUTED }).s(|s| s.tabular())))
}

fn preview(def: &Definition) -> Option<El> {
    let instance = PREVIEWS.with(|p| {
        p.borrow_mut()
            .entry(def.kind)
            .or_insert_with(|| WidgetInstance {
                id: format!("{PREVIEW_PREFIX}{}", def.kind),
                kind: def.kind.to_string(),
                config: (def.default_config)(),
                place: Default::default(),
            })
            .clone()
    });
    Some(mount_widget(&instance)?.view(true))
}

/// Six dots: the drag handle.
fn grip() -> Vec<s::Shape> {
    vec![
        s::circle(9.0, 6.0, 1.0),
        s::circle(15.0, 6.0, 1.0),
        s::circle(9.0, 12.0, 1.0),
        s::circle(15.0, 12.0, 1.0),
        s::circle(9.0, 18.0, 1.0),
        s::circle(15.0, 18.0, 1.0),
    ]
}

/// The settings badge's outline drawing (it reads at 12 px where a glyph blurs).
fn sliders() -> Vec<s::Shape> {
    vec![
        s::path("M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3"),
        s::path("M14 2v4M8 10v4M16 18v4"),
    ]
}

/// The width the previews stand in (logical px), the widest of them (the AI limits tiles).
const PREVIEW_COLUMN: f32 = 250.0;

fn widget_card(def: &Definition, placed: &[String]) -> El {
    let kind = def.kind;
    let count = placed.len();
    let first = placed.first().cloned();
    // One card per line, the whole width: the preview, then the name and description, then the
    // actions, so a long list reads top to bottom.
    row()
        .key(kind)
        .s(|s| {
            s.gap(16)
                .padding(10)
                .radius(16)
                .align(Align::Center)
                .bg("rgba(var(--ink),0.04)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.06)")
        })
        .child(
            // Previews differ in width: the column they stand in doesn't, so the names line up.
            row().s(|s| s.min_w(PREVIEW_COLUMN).shrink(0)).child(
                row()
                    .s(|s| s.padding(6).radius(18).bg(ui::dock::BACKGROUND).align(Align::Center))
                    .child(preview(def)),
            ),
        )
        .child(
            column()
                .s(|s| s.flex(1).gap(2).min_w(150))
                .child(label(def.name, 13, ui::TEXT).s(|s| s.weight(650)))
                .child(label(def.description, 11, ui::MUTED)),
        )
        .child(match (&first, def.settings.is_empty()) {
            (Some(id), false) => {
                let id = id.clone();
                Some(chip(None, Some(ChipIcon::Shapes(sliders())), Tone::Plain, move || {
                    edit_widget_settings(Some(&id))
                }))
            }
            _ => None,
        })
        .child(chip(
            Some(if count > 0 {
                format!("Dodaj kolejny ({count})")
            } else {
                "Dodaj".to_string()
            }),
            None,
            if count > 0 { Tone::Plain } else { Tone::Primary },
            move || add_widget(kind),
        ))
}

/// One widget in the dock's order: drag it, move it left or right, remove it.
fn order_item(instance: &WidgetInstance, dragged: &str) -> El {
    let id = instance.id.clone();
    let side = drop_side(&id);
    let name = crate::widgets::get_widget(&instance.kind)
        .map(|d| d.name.to_string())
        .unwrap_or_else(|| instance.kind.clone());
    let (left, right, remove) = (id.clone(), id.clone(), id.clone());
    let faded = dragged == id;
    let item = pressable().key(id.clone()).s(|s| {
        s.relative()
            .direction(crate::ui::Dir::Row)
            .align(Align::Center)
            .gap(4)
            .padding(4)
            .radius(10)
            .cursor(Cursor::Grab)
            .bg("rgba(var(--ink),0.05)")
            .opacity(if faded { 0.4 } else { 1.0 })
            .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
    });
    widget_drag_props(item, &id, "gallery-widget:")
        .child(side.map(|side| {
            view().s(|s| {
                let s = s.absolute().top(4).bottom(4).w(3).radius(2).bg(ui::BLUE);
                if side == "left" { s.left(-5) } else { s.right(-5) }
            })
        }))
        .child(icon_shapes(grip(), 14.0, ui::MUTED, 2.2))
        .child(chip(
            None,
            Some(ChipIcon::Name("chevron-left")),
            Tone::Plain,
            move || move_widget(&left, -1),
        ))
        .child(label(name, 12, ui::TEXT).s(|s| s.weight(600).padding(Sides::x(4.0)).nowrap()))
        .child(chip(
            None,
            Some(ChipIcon::Name("chevron-right")),
            Tone::Plain,
            move || move_widget(&right, 1),
        ))
        .child(chip(None, Some(ChipIcon::Name("x")), Tone::Danger, move || {
            remove_widget(&remove)
        }))
}

fn dock_order() -> El {
    let (widgets, two_rows, second_bar) = config::get(|c| (c.widgets.clone(), c.two_rows, c.second_bar));
    let dragged = widget_drag().source;
    // The dock's row, then its second row and the second bar while they are on.
    let places: Vec<(WidgetPlace, &str)> = [
        (WidgetPlace::Main, "Pasek główny"),
        (WidgetPlace::Upper, "Drugie piętro"),
        (WidgetPlace::Second, "Drugi pasek"),
    ]
    .into_iter()
    .filter(|(p, _)| match p {
        WidgetPlace::Main => true,
        WidgetPlace::Upper => two_rows,
        WidgetPlace::Second => second_bar,
    })
    .collect();
    let titled = places.len() > 1;
    column()
        .s(|s| s.gap(8))
        .child(label("Twój dock", 15, ui::TEXT).s(|s| s.weight(700)))
        .child(label(
            if titled {
                "Kolejność od lewej do prawej. Przeciągnij, aby zmienić kolejność albo przenieść widżet na inny pasek, tutaj albo w samym docku; czerwony „−” w docku usuwa widżet."
            } else {
                "Kolejność od lewej do prawej. Przeciągnij, aby zmienić kolejność, tutaj albo w samym docku; czerwony „−” w docku usuwa widżet."
            },
            11,
            ui::MUTED,
        ))
        .children(places.into_iter().map(|(place, title)| {
            let list: Vec<&WidgetInstance> = widgets.iter().filter(|w| place_of(&w.id) == place).collect();
            let empty = list.is_empty();
            column()
                .key(title)
                .s(|s| s.gap(6))
                .child(titled.then(|| {
                    label(title, 11, ui::MUTED)
                        .s(|s| s.weight(700).text_transform(TextTransform::Upper).letter_spacing(0.6))
                }))
                .child(
                    row()
                        .s(|s| s.gap(6).wrap(true))
                        .children(list.into_iter().map(|w| order_item(w, &dragged)))
                        .child(empty.then(|| {
                            label("Pusto: przenieś tu widżet z jego menu (prawy przycisk w docku)", 11, ui::MUTED)
                                .s(|s| s.padding(Sides::y(6.0)))
                        })),
                )
        }))
}

/// The caption buttons of the title bar, as Windows 11 draws them (46 px wide, the close red).
fn caption_button(glyph: &str, close: bool, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.w(46)
                .h(40)
                .radius(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Default)
                .hover(StateStyle::new().bg(if close { "#c42b1c" } else { "rgba(var(--ink),0.08)" }))
                .active(StateStyle::new().bg(if close { "#b0271a" } else { "rgba(var(--ink),0.05)" }))
        })
        .child(label(glyph, 10, "#fff").s(|s| s.font(crate::menu::FLUENT_FONT).line_height(1.0)))
}

/// Tarve's `TitleBar`: the window's own title bar, drawn in the app's style; it drags the window
/// (snap, double-click to maximize) and holds the minimize, maximize and close buttons.
fn title_bar() -> El {
    let window = crate::ui::window::current();
    let maximized = window.as_ref().is_some_and(Window::is_maximized);
    let (w1, w2, w3) = (window.clone(), window.clone(), window);
    row()
        .drag_region()
        .s(|s| s.h(40).shrink(0).align(Align::Center))
        .child(
            view()
                .s(|s| {
                    s.w(18)
                        .h(18)
                        .radius(5)
                        .bg("rgba(var(--ink),0.08)")
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .margin(Sides::all(0.0).left(12.0))
                })
                .child(crate::widgets::ui::windows_logo(9.0, None, None)),
        )
        .child(label("WindowsBar", 12, ui::TEXT).s(|s| s.margin(Sides::all(0.0).left(10.0)).flex(1).nowrap()))
        .child(caption_button("\u{E921}", false, move || {
            if let Some(w) = &w1 {
                w.minimize()
            }
        }))
        .child(caption_button(
            if maximized { "\u{E923}" } else { "\u{E922}" },
            false,
            move || {
                if let Some(w) = &w2 {
                    w.toggle_maximize()
                }
            },
        ))
        .child(caption_button("\u{E8BB}", true, move || {
            if let Some(w) = &w3 {
                w.close()
            }
        }))
}

/// The gallery window's view.
pub fn gallery_view() -> El {
    let g = gallery();
    let widgets = all_widgets();
    let placed: Vec<(String, String)> =
        config::get(|c| c.widgets.iter().map(|w| (w.kind.clone(), w.id.clone())).collect());
    let shown: Vec<Category> = match g.category {
        None => CATEGORIES.to_vec(),
        Some(c) => vec![c],
    };
    let mut sidebar = column()
        .s(|s| {
            s.w(220)
                .shrink(0)
                .align_self(Align::Stretch)
                .padding(14)
                .gap(4)
                .bg("rgba(var(--ink),0.03)")
                .border_width(Sides::all(0.0).right(1.0))
                .border_color("rgba(var(--ink),0.06)")
        })
        .child(
            label("USTAWIENIA", 11, ui::MUTED)
                .s(|s| s.weight(600).padding(Sides::all(0.0).left(10.0).bottom(4.0).top(6.0))),
        )
        .child(sidebar_item(
            "Pasek zadań",
            None,
            Some("settings"),
            g.page == Page::Settings,
            || set_gallery(|g| g.page = Page::Settings),
        ))
        .child(sidebar_item(
            "Motywy",
            None,
            Some("palette"),
            g.page == Page::Themes,
            || set_gallery(|g| g.page = Page::Themes),
        ))
        .child(
            label("WIDŻETY", 11, ui::MUTED)
                .s(|s| s.weight(600).padding(Sides::all(0.0).left(10.0).bottom(4.0).top(16.0))),
        )
        .child(sidebar_item(
            "Wszystkie",
            Some(widgets.len()),
            None,
            g.page == Page::Widgets && g.category.is_none(),
            || {
                set_gallery(|g| {
                    g.page = Page::Widgets;
                    g.category = None;
                })
            },
        ));
    for c in CATEGORIES {
        let count = widgets.iter().filter(|w| w.category == c).count();
        if count == 0 {
            continue;
        }
        sidebar = sidebar.child(
            sidebar_item(
                c.label(),
                Some(count),
                None,
                g.page == Page::Widgets && g.category == Some(c),
                move || {
                    set_gallery(|g| {
                        g.page = Page::Widgets;
                        g.category = Some(c);
                    })
                },
            )
            .key(format!("{c:?}")),
        );
    }
    let content = if g.page == Page::Settings {
        settings::settings_page()
    } else if g.page == Page::Themes {
        themes::themes_page()
    } else {
        let mut col = column().s(|s| s.padding(24).gap(24)).child(dock_order());
        for category in shown {
            let list: Vec<_> = widgets.iter().filter(|w| w.category == category).collect();
            if list.is_empty() {
                continue;
            }
            col = col.child(
                column()
                    .key(format!("{category:?}"))
                    .s(|s| s.gap(10))
                    .child(
                        label(category.label(), 13, ui::MUTED)
                            .s(|s| s.weight(700).text_transform(TextTransform::Upper).letter_spacing(0.6)),
                    )
                    .child(
                        column()
                            .s(|s| s.gap(8))
                            .children(list.iter().map(|def| {
                                let ids: Vec<String> = placed
                                    .iter()
                                    .filter(|(k, _)| k == def.kind)
                                    .map(|(_, id)| id.clone())
                                    .collect();
                                widget_card(def, &ids)
                            })),
                    ),
            );
        }
        col
    };
    // The settings dialog of the widget being edited, over everything (a portal).
    widget_settings::widget_settings_modal();
    column()
        .s(|s| s.w(pct(100.0)).h(pct(100.0)).bg(crate::theme::settings_background()))
        .child(title_bar())
        .child(
            row()
                .s(|s| s.flex(1).min_h(0).align(Align::Stretch))
                .child(sidebar)
                .child(
                    scroll()
                        .s(|s| s.flex(1).min_h(0).align_self(Align::Stretch))
                        .child(content),
                ),
        )
}

/// Opens the gallery once the dock is up: `--widgets` / `--settings` on the command line.
pub fn open_from_args(argv: &[String]) {
    if argv.iter().any(|a| a == "--settings") {
        open_gallery(Page::Settings);
    } else if argv.iter().any(|a| a == "--widgets") {
        open_gallery(Page::Widgets);
    }
}
