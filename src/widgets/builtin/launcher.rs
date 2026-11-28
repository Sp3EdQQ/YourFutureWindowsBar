//! Port of `src/widgets/builtin/launcher/` (shared, recent, search, commands, screen time, day
//! timeline): starting things, and where the day went.

use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::{Menu, MenuItem, show_dock_menu};
use crate::native::desktop::{open_run_dialog, open_start_menu};
use crate::services::clock::local::{from_local, local_time};
use crate::services::clock::now_ms;
use crate::services::icons::icon_for;
use crate::services::launcher_screen_time::{
    AppKind, DayUsage, acquire_screen_time, format_duration, kind_of, top_apps, usage_today,
};
use crate::services::launcher_shortcuts::{recent_items, shortcut_for};
use crate::services::windows::{activate_app, launch, open_file_location};
use crate::theme::ui;
use crate::ui::image::Pixels;
use crate::ui::{Align, El, Justify, Sides, Style, column, pressable, row, text, view};
use crate::widgets::magnify::{
    RowId, SEARCH_TYPE, dock_index, dock_metrics, in_group, magnify_styles, search_look, search_slots,
};
use crate::widgets::ui::{Tile, icon_hover, sparkline};
use crate::widgets::{Category, Definition, Meta, Setting, define};

// ---------------------------------------------------------------- shared

/// Segoe Fluent Icons, as the shell draws these glyphs.
pub const FLUENT_FONT: &str = "Segoe Fluent Icons, Segoe MDL2 Assets";

pub mod fluent {
    pub const HISTORY: u32 = 0xe81c;
    pub const SEARCH: u32 = 0xe721;
    pub const COMMAND: u32 = 0xe756;
    pub const CLOCK: u32 = 0xe823;
    pub const TIMELINE: u32 = 0xe9d9;
    pub const RUN: u32 = 0xe768;
    pub const APPS: u32 = 0xe74c;
    pub const FOLDER: u32 = 0xe8b7;
    pub const OPEN_FOLDER: u32 = 0xe838;
}

/// One glyph as a menu icon (a private-use character the menu draws in Segoe Fluent Icons).
pub fn glyph_icon(code: u32) -> String {
    char::from_u32(code).map(String::from).unwrap_or_default()
}

/// `<Glyph>`: a Fluent glyph centred in a square box.
pub fn glyph(code: u32, size: f32, color: Option<&str>) -> El {
    let ch = char::from_u32(code).map(String::from).unwrap_or_default();
    let color = color.unwrap_or(ui::TEXT).to_string();
    view()
        .s(|s| {
            s.w(size)
                .h(size)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
        })
        .child(text(ch).s(move |s| s.font_size(size).fg(color.as_str()).font(FLUENT_FONT).line_height(1.0)))
}

/// A menu entry's icon from the item's shell icon, or the fallback glyph.
fn with_shell_icon(item: MenuItem, path: &str, fallback: u32) -> MenuItem {
    match icon_for(path, 16.0) {
        Some(icon) => item.image(Some(icon)),
        None => item.icon(&glyph_icon(fallback)),
    }
}

/// A round dot of `color` as a menu picture (the original's SVG circle icon: r 6 of 24).
fn dot_icon(color: &str) -> Rc<Pixels> {
    let c = crate::ui::color::Color::parse(color).unwrap_or(crate::ui::color::Color::WHITE);
    let size = 32u32;
    let (center, r) = (size as f32 / 2.0, size as f32 / 4.0);
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - center).powi(2) + (y as f32 + 0.5 - center).powi(2)).sqrt();
            let a = (r - d + 0.5).clamp(0.0, 1.0) * c.a;
            rgba.extend_from_slice(&[
                (c.r * 255.0).round() as u8,
                (c.g * 255.0).round() as u8,
                (c.b * 255.0).round() as u8,
                (a * 255.0).round() as u8,
            ]);
        }
    }
    Rc::new(Pixels::new(size, size, rgba))
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn tip_id(ctx: &crate::widgets::Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

// ---------------------------------------------------------------- recent

const RECENT_LIMIT: usize = 12;

fn recent_menu_items() -> Vec<MenuItem> {
    recent_items(RECENT_LIMIT)
        .into_iter()
        .map(|item| {
            let shown = if item.target.is_empty() {
                item.path.clone()
            } else {
                item.target.clone()
            };
            let (open, reveal) = (item.path.clone(), shown.clone());
            // The shortcut itself, as Explorer opens a Recent entry; the item's own shell icon (the
            // target's), as Explorer lists Recent.
            let entry =
                MenuItem::new(&item.name, move || launch(&open)).on_context_menu(move || open_file_location(&reveal));
            with_shell_icon(entry, &shown, fluent::HISTORY)
        })
        .collect()
}

fn open_recent_folder() -> MenuItem {
    MenuItem::new("Otwórz folder Ostatnie", || launch("shell:recent")).icon(&glyph_icon(fluent::OPEN_FOLDER))
}

fn open_recent_list() {
    let list = recent_menu_items();
    let subtitle = if list.is_empty() {
        "Nic nie otwierano ostatnio"
    } else {
        "Kliknij, aby otworzyć · prawy przycisk pokazuje w folderze"
    };
    show_dock_menu(Menu {
        title: "Ostatnio otwierane".into(),
        subtitle: subtitle.into(),
        sections: vec![list, vec![open_recent_folder()]],
        ..Default::default()
    });
}

fn recent() -> Definition {
    define(
        Meta {
            kind: "launcher-recent",
            name: "Ostatnio otwierane",
            description: "Pliki i foldery otwierane ostatnio (shell:recent), z ikonami systemu Windows.",
            category: Category::Apps,
        },
        |_| (),
        |_, ctx, preview| {
            let lines = ui::tile::lines();
            let label = ctx.get_bool("showLabel");
            let mut tile = Tile::new()
                .padding(Sides::x(10.0).right(if label { 12.0 } else { 10.0 }))
                .gap(8)
                .preview(preview)
                .tip(&tip_id(ctx), || {
                    let mut lines = vec!["Ostatnio otwierane".to_string()];
                    lines.extend(recent_items(3).into_iter().map(|i| i.name));
                    lines.push("Kliknij, aby zobaczyć listę".into());
                    lines
                })
                .child(glyph(fluent::HISTORY, 18.0, None));
            if !preview {
                tile = tile.on_click(open_recent_list);
            }
            if label {
                tile = tile.child(
                    column()
                        .s(|s| s.gap(lines.gap))
                        .child(text("Ostatnie").s(|s| {
                            s.font_size(lines.primary)
                                .weight(600)
                                .fg(ui::TEXT)
                                .line_height(lines.line_height)
                        }))
                        .child(
                            row().child(text(if preview { "12 elementów" } else { "Pliki i foldery" }).s(|s| {
                                s.font_size(lines.secondary)
                                    .fg(ui::MUTED)
                                    .line_height(lines.line_height)
                            })),
                        ),
                );
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "showLabel": true })))
    .settings(vec![
        Setting::toggle("showLabel", "Pokazuj nazwę").describe("Po wyłączeniu kafelek pokazuje tylko ikonę."),
    ])
    .menu(|_: &(), _| {
        let mut items = recent_menu_items();
        items.truncate(6);
        vec![items, vec![open_recent_folder()]]
    })
}

// ---------------------------------------------------------------- search

/// Standalone widths, when the box is not next to Start or Apps.
fn search_tile_width(look: &str) -> f32 {
    match look {
        "label" => 112.0,
        "wide" => 220.0,
        _ => 150.0,
    }
}

/// A search box like the taskbar's. The dock takes no keyboard focus and its menu has no text
/// field, so typing happens in Windows Search itself: a click opens Start (whose search starts as
/// you type), the same SC_TASKLIST command the Start widget sends for "Wyszukaj".
///
/// Placed right next to Start or Apps it joins their group, as the taskbar's Search sits between
/// Start and the app buttons; "Jak w systemie Windows" draws it as Taskbar settings > Search says.
fn search() -> Definition {
    define(
        Meta {
            kind: SEARCH_TYPE,
            name: "Wyszukaj",
            description: "Pole wyszukiwania, które otwiera wyszukiwanie systemu Windows. Obok przycisku Start wygląda jak na pasku zadań Windows.",
            category: Category::Apps,
        },
        |_| (),
        |_, ctx, preview| {
            let look = search_look(&ctx.get_str("width"));
            let shown = if look == "hidden" { "icon" } else { look };
            let grouped = !preview && in_group(ctx.instance_id());
            let click = |tile: Tile| if preview { tile } else { tile.on_click(open_start_menu) };
            let label = || {
                text("Wyszukaj").s(|s| s.font_size(ui::tile::lines().primary).fg(ui::MUTED).nowrap())
            };

            if grouped && shown == "icon" {
                // One app slot, magnified with the icons like the Start button.
                let magnify = magnify_styles(RowId::Dock, dock_index(ctx.instance_id(), 0), &dock_metrics());
                let size = (magnify.size * 18.0 / 32.0).round();
                return pressable()
                    .on_click(open_start_menu)
                    .s(|s| {
                        s.relative()
                            .w(ui::app::slot() as f32)
                            .h(ui::tile::height() as f32)
                            .radius(10)
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .cursor(crate::ui::Cursor::Pointer)
                            .shrink(0)
                    })
                    .style(icon_hover(true, false))
                    .style(magnify.slot)
                    .child(
                        view().style(magnify.boxed).child(
                            view()
                                .s(|s| s.align(Align::Center).justify(Justify::Center))
                                .style(magnify.icon)
                                .child(glyph(fluent::SEARCH, size, None)),
                        ),
                    );
            }

            if grouped {
                // A whole number of app slots, so the group's magnification keeps its spacing.
                let width = search_slots(shown) as f32 * ui::app::slot() as f32;
                let tile = Tile::new()
                    .width(width - 8.0)
                    .padding(Sides::x(12.0))
                    .gap(9)
                    .style(Style::new().radius(ui::tile::height() as f32 / 2.0))
                    .child(glyph(fluent::SEARCH, 16.0, Some(ui::MUTED)))
                    .child(label());
                return view()
                    .s(|s| {
                        s.w(width)
                            .h(ui::tile::height() as f32)
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .shrink(0)
                    })
                    .child(click(tile).build());
            }

            if shown == "icon" {
                let tile = Tile::new()
                    .padding(Sides::x(12.0))
                    .preview(preview)
                    .child(glyph(fluent::SEARCH, 18.0, None));
                return click(tile).build();
            }
            let tile = Tile::new()
                .width(search_tile_width(shown))
                .padding(Sides::x(12.0))
                .gap(9)
                .preview(preview)
                .child(glyph(fluent::SEARCH, 16.0, Some(ui::MUTED)))
                .child(label());
            click(tile).build()
        },
    )
    .config(|| obj(json!({ "width": "system" })))
    .settings(vec![Setting::choice(
        "width",
        "Wygląd",
        &[
            ("system", "Jak w systemie Windows"),
            ("icon", "Tylko ikona wyszukiwania"),
            ("label", "Ikona i etykieta wyszukiwania"),
            ("normal", "Pole wyszukiwania"),
            ("wide", "Szerokie pole wyszukiwania"),
        ],
    )])
    .hidden(|_: &(), ctx| search_look(&ctx.get_str("width")) == "hidden")
    .menu(|_: &(), _| {
        vec![
            vec![
                MenuItem::new("Wyszukaj w systemie Windows", open_start_menu).icon("search"),
                MenuItem::new("Wyszukaj w plikach", || launch("search-ms:")).icon("folder"),
                MenuItem::new("Uruchom", open_run_dialog).icon(&glyph_icon(fluent::RUN)),
            ],
            vec![MenuItem::new("Ustawienia paska zadań", || launch("ms-settings:taskbar")).icon("settings")],
        ]
    })
}

// ---------------------------------------------------------------- commands

/// "C:\…": an app started from a file, which a Start shortcut may start instead.
fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// The apps used most this week, started through their Start menu shortcut when there is one, as
/// Start starts them.
fn frequent() -> Vec<MenuItem> {
    top_apps(7, 8)
        .into_iter()
        .map(|app| {
            let link = if is_drive_path(&app.exe) {
                shortcut_for(&app.exe)
            } else {
                None
            };
            let path = link.as_ref().map_or_else(|| app.exe.clone(), |l| l.path.clone());
            let label = link.as_ref().map_or_else(|| app.name.clone(), |l| l.name.clone());
            let p = path.clone();
            with_shell_icon(MenuItem::new(&label, move || launch(&p)), &path, fluent::APPS)
        })
        .collect()
}

/// Type a command to start an app: the dock takes no keyboard focus and its menu has no text
/// field, so typing goes to Windows' own command box, the Run dialog (Explorer's File > Run, as
/// the Win+X menu opens it). The right-click menu lists the apps used most this week.
fn commands() -> Definition {
    define(
        Meta {
            kind: "launcher-commands",
            name: "Polecenia",
            description: "Wpisz polecenie lub nazwę aplikacji do otwarcia (okno Uruchamianie systemu Windows) i skróty do najczęściej używanych aplikacji.",
            category: Category::Productivity,
        },
        |ctx| ctx.hold(acquire_screen_time()),
        |_, ctx, preview| {
            let label = ctx.get_bool("showLabel");
            let mut tile = Tile::new()
                .padding(Sides::x(10.0).right(if label { 12.0 } else { 10.0 }))
                .preview(preview)
                .tip(&tip_id(ctx), || {
                    vec![
                        "Uruchamianie (Win+R)".into(),
                        "Wpisz nazwę programu, folderu lub adres".into(),
                        "Najczęściej używane aplikacje pod prawym przyciskiem".into(),
                    ]
                })
                .child(glyph(fluent::COMMAND, 18.0, None));
            if !preview {
                tile = tile.on_click(open_run_dialog);
            }
            if label {
                tile = tile.child(text("Uruchom").s(|s| {
                    s.font_size(ui::tile::lines().primary)
                        .weight(600)
                        .fg(ui::TEXT)
                        .nowrap()
                }));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "showLabel": true })))
    .settings(vec![Setting::toggle("showLabel", "Pokazuj nazwę")])
    .menu(|_: &(), _| {
        vec![
            vec![MenuItem::new("Uruchom…", open_run_dialog).icon(&glyph_icon(fluent::RUN))],
            frequent(),
            vec![MenuItem::new("Wszystkie aplikacje", || launch("shell:AppsFolder")).icon(&glyph_icon(fluent::APPS))],
        ]
    })
}

// ---------------------------------------------------------------- screen time

const DEMO_HOURS: [f64; 16] = [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1500.0, 3000.0, 3300.0, 2700.0, 1200.0, 2400.0, 3400.0, 3100.0,
];

fn app_items(days: usize) -> Vec<MenuItem> {
    top_apps(days, 5)
        .into_iter()
        .map(|app| {
            let name = if app.name.is_empty() { &app.key } else { &app.name };
            let label = format!("{name} — {}", format_duration(app.seconds));
            let (key, exe) = (app.key.clone(), app.exe.clone());
            with_shell_icon(
                MenuItem::new(&label, move || activate_app(&key, Some(&exe))),
                &app.exe,
                fluent::APPS,
            )
        })
        .collect()
}

fn screen_time() -> Definition {
    define(
        Meta {
            kind: "launcher-screen-time",
            name: "Czas przed ekranem",
            description: "Ile czasu spędzasz w każdej aplikacji dziś i w tym tygodniu (bez nieobecności dłuższych niż 5 min).",
            category: Category::Productivity,
        },
        |ctx| ctx.hold(acquire_screen_time()),
        |_, ctx, preview| {
            let lines = ui::tile::lines();
            let day = usage_today();
            let hour = local_time(now_ms()).wHour as usize;
            let real: Vec<f64> = day.hours.iter().take(hour + 1).copied().collect();
            let demo = preview && day.total == 0.0;
            let hours = if demo {
                DEMO_HOURS.to_vec()
            } else if real.len() >= 2 {
                real
            } else {
                std::iter::once(0.0).chain(real).collect()
            };
            let total = if demo { 7.6 * 3600.0 } else { day.total };
            let chart_height = (ui::tile::height() as f32 - 14.0).clamp(14.0, 32.0);
            Tile::new()
                .icon(glyph(0xe7f4, ui::app::icon() as f32 - 4.0, Some(ui::BLUE)))
                .value(format_duration(total), None)
                .width(150)
                .padding(Sides::x(10.0))
                .gap(8)
                .preview(preview)
                .tip(&tip_id(ctx), || {
                    let mut tip = vec![format!(
                        "Dziś: {} przy komputerze",
                        format_duration(usage_today().total)
                    )];
                    tip.extend(top_apps(1, 3).into_iter().map(|app| {
                        let name = if app.name.is_empty() { app.key } else { app.name };
                        format!("{name}: {}", format_duration(app.seconds))
                    }));
                    tip.push("Liczy aplikację na pierwszym planie, gdy używasz klawiatury lub myszy;".into());
                    tip.push("ponad 5 min bez użycia, zablokowany lub wyłączony ekran się nie liczą.".into());
                    tip.push("Wykres: minuty na godzinę od północy".into());
                    tip
                })
                .child(
                    column()
                        .s(|s| s.gap(lines.gap).w(58))
                        .child(text("Dziś").s(|s| {
                            s.font_size(lines.secondary)
                                .fg(ui::MUTED)
                                .line_height(lines.line_height)
                        }))
                        .child(text(format_duration(total)).s(|s| {
                            s.font_size(lines.primary)
                                .weight(700)
                                .fg(ui::TEXT)
                                .tabular()
                                .line_height(lines.line_height)
                                .nowrap()
                        })),
                )
                .child(sparkline(&hours, 64.0, chart_height, ui::BLUE))
                .build()
        },
    )
    .menu(|_: &(), _| {
        let clock = glyph_icon(fluent::CLOCK);
        let none = |label: &str| vec![MenuItem::new(label, || {}).icon(&clock)];
        let today = app_items(1);
        let week = app_items(7);
        vec![
            vec![MenuItem::new(&format!("Dziś: {}", format_duration(usage_today().total)), || {}).icon(&clock)],
            if today.is_empty() { none("Nic nie zliczono dziś") } else { today },
            vec![MenuItem::new("Ten tydzień", || {}).icon(&glyph_icon(fluent::TIMELINE))],
            if week.is_empty() { none("Nic nie zliczono w tym tygodniu") } else { week },
        ]
    })
}

// ---------------------------------------------------------------- day timeline

/// The day in 20-minute cells, each coloured by the kind of app used most in it.
const CELLS: usize = 72;
const CELL_S: f64 = 86_400.0 / CELLS as f64;
const BAR_WIDTH: f32 = 180.0;

fn cells(day: &DayUsage) -> Vec<Option<AppKind>> {
    let mut out: Vec<Vec<(AppKind, f64)>> = vec![Vec::new(); CELLS];
    for (start, end, key) in &day.spans {
        let kind = kind_of(key, day.apps.get(key));
        let first = (start / CELL_S).floor().max(0.0) as usize;
        let last = ((end / CELL_S).floor().max(0.0) as usize).min(CELLS - 1);
        for (c, cell) in out.iter_mut().enumerate().take(last + 1).skip(first) {
            let overlap = end.min((c + 1) as f64 * CELL_S) - start.max(c as f64 * CELL_S);
            if overlap > 0.0 {
                match cell.iter_mut().find(|(k, _)| *k == kind) {
                    Some(entry) => entry.1 += overlap,
                    None => cell.push((kind, overlap)),
                }
            }
        }
    }
    out.into_iter()
        .map(|m| {
            let mut best = None;
            let mut most = 0.0;
            for (k, s) in m {
                if s > most {
                    best = Some(k);
                    most = s;
                }
            }
            best
        })
        .collect()
}

fn demo_day() -> DayUsage {
    let mut day = DayUsage::default();
    let mut add = |from: f64, to: f64, key: &str| {
        day.spans.push((from * 3600.0, to * 3600.0, key.to_string()));
        day.total += (to - from) * 3600.0;
    };
    add(8.5, 10.0, "code.exe");
    add(10.0, 10.7, "teams.exe");
    add(10.7, 12.2, "chrome.exe");
    add(13.3, 15.5, "code.exe");
    add(15.5, 16.0, "spotify.exe");
    add(16.0, 17.6, "winword.exe");
    day
}

fn kind_totals(day: &DayUsage) -> Vec<(AppKind, f64)> {
    let mut totals: Vec<(AppKind, f64)> = Vec::new();
    for (key, app) in &day.apps {
        let kind = kind_of(key, Some(app));
        match totals.iter_mut().find(|(k, _)| *k == kind) {
            Some(t) => t.1 += app.seconds,
            None => totals.push((kind, app.seconds)),
        }
    }
    totals.sort_by(|a, b| b.1.total_cmp(&a.1));
    totals
}

/// Seconds since local midnight.
fn seconds_today(now: f64) -> f64 {
    let mut t = local_time(now);
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = (0, 0, 0, 0);
    (now - from_local(&t)) / 1000.0
}

fn day_timeline() -> Definition {
    define(
        Meta {
            kind: "launcher-day-timeline",
            name: "Oś dnia",
            description: "Dzisiejszy dzień w jednej linii, w kolorach rodzaju używanej aplikacji (dane z Czasu przed ekranem).",
            category: Category::Productivity,
        },
        |ctx| ctx.hold(acquire_screen_time()),
        |_, ctx, preview| {
            let real = usage_today();
            let day = if preview && real.total == 0.0 { demo_day() } else { real };
            let list = cells(&day);
            let now = if preview {
                CELLS
            } else {
                (seconds_today(now_ms()) / CELL_S).floor().max(0.0) as usize
            };
            let cell = BAR_WIDTH / CELLS as f32;
            let lines = ui::tile::lines();
            let tile_h = ui::tile::height();
            // The hour scale needs a 44 px tile (the 56 px bar); below it the title and the line fit
            // and the scale is in the tooltip (three lines in a 28-36 px tile were cut at the top).
            let scale = tile_h >= 44.0;
            let gap = if scale {
                (lines.gap + 3.0).max(4.0)
            } else if tile_h < 32.0 {
                3.0
            } else {
                5.0
            };
            let bar = row()
                .s(|s| s.h(8).radius(4).clip().bg(ui::TRACK).w(BAR_WIDTH))
                .children(list.iter().enumerate().map(|(i, kind)| {
                    let bg = match kind {
                        Some(k) => k.color(),
                        None if i < now => "rgba(var(--ink),0.16)",
                        None => ui::TRACK,
                    };
                    view().s(move |s| s.w(cell).h(8).bg(bg).shrink(0))
                }));
            let mut col = column()
                .s(|s| s.gap(gap as f32).flex(1).justify(Justify::Center))
                .child(
                    row()
                        .s(|s| s.align(Align::Center))
                        .child(text("Dziś").s(|s| {
                            s.font_size(lines.secondary)
                                .fg(ui::MUTED)
                                .flex(1)
                                .line_height(1.2)
                        }))
                        .child(text(format_duration(day.total)).s(|s| {
                            s.font_size(lines.secondary)
                                .weight(700)
                                .fg(ui::TEXT)
                                .tabular()
                                .line_height(1.2)
                        })),
                )
                .child(bar);
            if scale {
                col = col.child(row().children(["0h", "6h", "12h", "18h", "24h"].into_iter().enumerate().map(
                    |(i, label)| {
                        text(label).s(move |s| {
                            s.font_size(9)
                                .fg(ui::FAINT)
                                .flex(if i == 4 { 0.0 } else { 1.0 })
                                .line_height(1.15)
                        })
                    },
                )));
            }
            Tile::new()
                .icon(glyph(0xe787, ui::app::icon() as f32 - 4.0, None))
                .value(format_duration(day.total), None)
                .width(BAR_WIDTH + 20.0)
                .padding(Sides::x(10.0))
                .preview(preview)
                .tip(&tip_id(ctx), || {
                    let day = usage_today();
                    let mut tip = vec![format!("Dziś: {} przy komputerze", format_duration(day.total))];
                    tip.extend(
                        kind_totals(&day)
                            .into_iter()
                            .map(|(kind, seconds)| format!("{}: {}", kind.label(), format_duration(seconds))),
                    );
                    tip.push("Każdy odcinek to 20 min, w kolorze rodzaju aplikacji najczęściej w nim używanej".into());
                    tip.push("Od 0:00 do 24:00; nieobecności dłuższe niż 5 min się nie liczą".into());
                    tip
                })
                .child(col)
                .build()
        },
    )
    .menu(|_: &(), _| {
        let items: Vec<MenuItem> = kind_totals(&usage_today())
            .into_iter()
            .map(|(kind, seconds)| {
                MenuItem::new(&format!("{} — {}", kind.label(), format_duration(seconds)), || {})
                    .image(Some(dot_icon(kind.color())))
            })
            .collect();
        if items.is_empty() {
            vec![vec![MenuItem::new("Nic nie zliczono dziś", || {})]]
        } else {
            vec![items]
        }
    })
}

/// The launcher widgets, in the original's order (`launcher/index.ts`).
pub fn definitions() -> Vec<Definition> {
    vec![recent(), search(), commands(), screen_time(), day_timeline()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_follow_the_main_kind() {
        let day = demo_day();
        let list = cells(&day);
        assert_eq!(list.len(), CELLS);
        // 9:00 (cell 27) is code, 11:00 (cell 33) chrome, 3:00 nothing.
        assert_eq!(list[27], Some(AppKind::Dev));
        assert_eq!(list[33], Some(AppKind::Browser));
        assert_eq!(list[9], None);
        assert!(is_drive_path("C:\\x.exe") && !is_drive_path("shell:appsfolder\\x"));
        assert_eq!(dot_icon("#ff0000").rgba.len(), 32 * 32 * 4);
    }
}
