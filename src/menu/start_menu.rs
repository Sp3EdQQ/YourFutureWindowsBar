//! The dock's own Start menu, in place of Windows': it opens above the dock (never over it) in the
//! dock's theme. Search across the apps and the recent files, the pinned apps, the recent files,
//! every app by letter, the account and the power options. The window takes the keyboard (the
//! search field), and closes on Esc, on a click elsewhere, or once something is started.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};

use super::fluent_glyph;
use super::hover_tip::hide_tip;
use crate::native::desktop::{sign_out, sleep};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::win32::{cursor_pos, monitor_at, take_foreground};
use crate::rt;
use crate::services::clock::local::local_time;
use crate::services::clock::now_ms;
use crate::services::launcher_shortcuts::Shortcut;
use crate::services::start_menu::{self as data, App};
use crate::services::windows::{launch, launch_as_admin, open_file_location};
use crate::theme::ui;
use crate::ui::controls::{InputOptions, input_with, set_input_value, shadow};
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, focus_id, on_any_press, open};
use crate::ui::{
    Align, Cursor, Easing, El, Fit, Justify, Length, MotionValues, Prop, StateStyle, Style, Transform, column, image,
    label, pressable, row, scroll, view,
};

const TITLE: &str = "WindowsBar Start";
const WIDTH: f32 = 640.0;
/// The panel's height, less on a short screen.
const HEIGHT: f32 = 680.0;
/// Between the dock and the menu.
const GAP: f32 = 12.0;
const PAD: f32 = 28.0;
const PANEL_ID: &str = "start-menu-panel";
const SEARCH_ID: &str = "start-menu-search";
const TILE_ICON: f32 = 34.0;
const ROW_ICON: f32 = 24.0;
const FILE_ICON: f32 = 28.0;
const COLUMNS: f32 = 6.0;
/// How many apps and files a search lists.
const APP_HITS: usize = 7;
const FILE_HITS: usize = 4;

// Segoe Fluent Icons.
const G_SEARCH: u32 = 0xe721;
const G_CLEAR: u32 = 0xe711;
const G_SETTINGS: u32 = 0xe713;
const G_FOLDER: u32 = 0xe838;
const G_POWER: u32 = 0xe7e8;
const G_LOCK: u32 = 0xe72e;
const G_SIGN_OUT: u32 = 0xf3b1;
const G_SLEEP: u32 = 0xe708;
const G_RESTART: u32 = 0xe777;
const G_NEXT: u32 = 0xe76c;
const G_BACK: u32 = 0xe76b;
const G_PIN: u32 = 0xe718;
const G_UNPIN: u32 = 0xe77a;
const G_ADMIN: u32 = 0xea18;
const G_OPEN: u32 = 0xe8a7;
const G_LEFT: u32 = 0xe72b;
const G_RIGHT: u32 = 0xe72a;
const G_FIRST: u32 = 0xe892;
const G_WEB: u32 = 0xe774;
const G_DOCUMENT: u32 = 0xe8a5;
const G_APP: u32 = 0xe74c;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Page {
    #[default]
    Home,
    All,
}

/// What a right-click opened the small menu for.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    App(String),
    File(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Popup {
    target: Target,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Ui {
    query: String,
    page: Page,
    /// The search result Enter starts.
    selected: usize,
    popup: Option<Popup>,
    power: bool,
    height: f32,
    /// Counts the openings: the panel is a new element each time, so it enters again.
    opened: u32,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    shown: bool,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    anchor: String,
    last_bounds: (i32, i32, i32, i32),
}

thread_local! {
    static UI: Store<Ui> = Store::new(Ui { height: HEIGHT, ..Default::default() });
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
    /// The Start button the menu is open from ("" when closed), for its highlight.
    static OPEN: Store<String> = Store::new(String::new());
    /// Development captures: the panel at a given size without a window.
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

/// Draws the menu again (data or an icon came in).
fn refresh() {
    match with(|s| s.window.clone()) {
        Some(w) if !CAPTURE.with(Cell::get) => w.invalidate(),
        _ => crate::ui::window::invalidate_all(),
    }
}

fn solid_background() -> String {
    crate::theme_packs::css(crate::theme_packs::active().popup.with_alpha(1.0))
}

fn nowrap(text: impl Into<String>, size: f32, color: &str) -> El {
    label(text, size, color).s(|s| s.nowrap().ellipsis().clip())
}

// ---------------------------------------------------------------- actions

fn start(path: &str) {
    launch(path);
    close_start_menu();
}

fn start_app(app: &App) {
    start(&app.path());
}

fn start_file(file: &Shortcut) {
    // The .lnk in shell:recent opens the file as Explorer's "Ostatnie" does.
    start(if file.target.is_empty() {
        &file.path
    } else {
        &file.target
    });
}

/// What a search lists, in the order Up/Down walk it.
#[derive(Clone, Debug)]
enum Hit {
    App(App),
    File(Shortcut),
    Files(String),
    Web(String),
}

fn hits(query: &str) -> Vec<Hit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Hit> = data::search_apps(q, APP_HITS).into_iter().map(Hit::App).collect();
    out.extend(data::search_recent(q, FILE_HITS).into_iter().map(Hit::File));
    out.push(Hit::Files(q.to_string()));
    out.push(Hit::Web(q.to_string()));
    out
}

fn run_hit(hit: &Hit) {
    match hit {
        Hit::App(app) => start_app(app),
        Hit::File(file) => start_file(file),
        Hit::Files(q) => start(&data::search_files_uri(q)),
        Hit::Web(q) => start(&data::search_web_uri(q)),
    }
}

fn run_selected() {
    let u = ui();
    let list = hits(&u.query);
    if let Some(hit) = list.get(u.selected.min(list.len().saturating_sub(1))) {
        run_hit(hit);
    }
}

fn set_query(value: String) {
    set_ui(|u| {
        u.query = value;
        u.selected = 0;
        u.popup = None;
        u.power = false;
    });
}

fn clear_query() {
    set_input_value(SEARCH_ID, "");
    set_query(String::new());
}

fn show_page(page: Page) {
    set_ui(|u| {
        u.page = page;
        u.popup = None;
        u.power = false;
    });
}

fn close_popups() {
    set_ui(|u| {
        u.popup = None;
        u.power = false;
    });
}

fn open_popup(target: Target, x: f32, y: f32) {
    set_ui(|u| {
        u.popup = Some(Popup { target, x, y });
        u.power = false;
    });
}

// ---------------------------------------------------------------- pieces

/// A plain button with a Fluent glyph (the footer's).
fn glyph_button(code: u32, tip: &str, on: bool, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .key(tip.to_string())
        .s(move |s| {
            s.w(38)
                .h(38)
                .radius(8)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(if on {
                    "rgba(var(--ink),0.1)"
                } else {
                    "rgba(var(--ink),0)"
                })
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                .active(StateStyle::new().transform(Transform::scale(0.92)))
        })
        .child(fluent_glyph(code, 16.0, ui::TEXT))
}

/// The app's icon, or a quiet square while it is read.
fn app_icon(path: &str, size: f32) -> El {
    match data::icon(path, size, refresh) {
        Some(px) => image(px, size, size, Fit::Contain).s(|s| s.radius(0).shrink(0)),
        None => view().s(move |s| {
            s.w(size)
                .h(size)
                .radius(size / 4.0)
                .shrink(0)
                .bg("rgba(var(--ink),0.07)")
        }),
    }
}

fn file_icon(file: &Shortcut, size: f32) -> El {
    let path = if file.target.is_empty() {
        &file.path
    } else {
        &file.target
    };
    match data::icon(path, size, refresh) {
        Some(px) => image(px, size, size, Fit::Contain).s(|s| s.radius(0).shrink(0)),
        None => view()
            .s(move |s| {
                s.w(size)
                    .h(size)
                    .shrink(0)
                    .align(Align::Center)
                    .justify(Justify::Center)
            })
            .child(fluent_glyph(G_DOCUMENT, size * 0.7, ui::MUTED)),
    }
}

fn section_header(title: &str, action: Option<El>) -> El {
    row()
        .s(|s| {
            s.align(Align::Center)
                .justify(Justify::Between)
                .h(32)
                .margin((6.0, 0.0))
        })
        .child(label(title, 14, ui::TEXT).s(|s| s.weight(650)))
        .child(action)
}

/// "Wszystkie ›" and "‹ Wróć": a small pill button.
fn pill(text: &str, glyph: u32, glyph_first: bool, on_click: impl Fn() + 'static) -> El {
    let g = fluent_glyph(glyph, 9.0, ui::TEXT);
    let t = label(text, 12, ui::TEXT).s(|s| s.weight(600));
    let (a, b) = if glyph_first { (g, t) } else { (t, g) };
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(8)
                .h(28)
                .padding((0.0, 12.0))
                .radius(14)
                .cursor(Cursor::Pointer)
                .bg("rgba(var(--ink),0.07)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.05)")
                .hover(StateStyle::new().bg("rgba(var(--ink),0.11)"))
                .active(StateStyle::new().transform(Transform::scale(0.96)))
        })
        .child(a)
        .child(b)
}

fn empty_note(text: &str) -> El {
    label(text, 12, ui::MUTED).s(|s| s.padding((14.0, 4.0)))
}

/// A pinned app: its icon over its name.
fn tile(app: &App) -> El {
    let (a, b, c) = (app.clone(), app.id.clone(), app.id.clone());
    let width = ((WIDTH - PAD * 2.0) / COLUMNS).floor();
    pressable()
        .key(format!("pin:{}", app.id))
        .on_click(move || start_app(&a))
        .on_context_menu(move |p| open_popup(Target::App(b.clone()), p.x, p.y))
        .s(move |s| {
            s.w(width)
                .h(96)
                .gap(8)
                .padding((0.0, 6.0))
                .radius(8)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.07)"))
                .active(StateStyle::new().transform(Transform::scale(0.95)))
        })
        .child(app_icon(&app.path(), TILE_ICON))
        // Two lines at most, as Start wraps a long name.
        .child(label(app.name.clone(), 11.5, ui::TEXT).s(move |s| {
            s.max_w(width - 12.0)
                .h(30)
                .clip()
                .text_align(crate::ui::TextAlign::Center)
        }))
        .id(format!("start-pin:{c}"))
}

/// A row of the app lists (Wszystkie, the search): icon, name, and a line under it.
fn app_row(app: &App, width: Length, sub: Option<&str>, selected: bool, size: f32) -> El {
    let (a, b) = (app.clone(), app.id.clone());
    let mut texts = column()
        .s(|s| s.flex(1).min_w(0).gap(1))
        .child(nowrap(app.name.clone(), 12.5, ui::TEXT));
    if let Some(sub) = sub {
        texts = texts.child(nowrap(sub.to_string(), 11.0, ui::MUTED));
    }
    pressable()
        .key(format!("app:{}", app.id))
        .on_click(move || start_app(&a))
        .on_context_menu(move |p| open_popup(Target::App(b.clone()), p.x, p.y))
        .s(move |s| row_style(s, width, if sub.is_some() { 48.0 } else { 40.0 }, selected))
        .child(app_icon(&app.path(), size))
        .child(texts)
}

fn row_style(s: Style, width: Length, height: f32, selected: bool) -> Style {
    s.row()
        .w(width)
        .h(height)
        .gap(12)
        .padding((0.0, 10.0))
        .radius(8)
        .align(Align::Center)
        .cursor(Cursor::Pointer)
        .bg(if selected {
            "rgba(var(--ink),0.09)"
        } else {
            "rgba(var(--ink),0)"
        })
        .hover(StateStyle::new().bg(if selected {
            "rgba(var(--ink),0.11)"
        } else {
            "rgba(var(--ink),0.06)"
        }))
}

/// "przed chwilą", "25 min temu", "2 godz. temu", "wczoraj o 15:58", "wtorek o 15:58", "27.10.2026".
fn when(ms: f64, now: f64) -> String {
    let ago = ((now - ms) / 1000.0).max(0.0);
    if ago < 60.0 {
        return "przed chwilą".into();
    }
    if ago < 3600.0 {
        return format!("{} min temu", (ago / 60.0).floor());
    }
    let (t, n) = (local_time(ms), local_time(now));
    let hm = format!("{}:{:02}", t.wHour, t.wMinute);
    let day = |st: &windows::Win32::Foundation::SYSTEMTIME| {
        crate::services::clock::local::from_local(&windows::Win32::Foundation::SYSTEMTIME {
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
            ..*st
        })
    };
    let days = ((day(&n) - day(&t)) / 86_400_000.0).round() as i64;
    if days == 0 {
        return format!("{} godz. temu", (ago / 3600.0).floor());
    }
    if days == 1 {
        return format!("wczoraj o {hm}");
    }
    if days < 7 {
        const NAMES: [&str; 7] = [
            "niedziela",
            "poniedziałek",
            "wtorek",
            "środa",
            "czwartek",
            "piątek",
            "sobota",
        ];
        return format!("{} o {hm}", NAMES[t.wDayOfWeek as usize % 7]);
    }
    format!("{}.{:02}.{}", t.wDay, t.wMonth, t.wYear)
}

/// The folder a file is in ("C:\Users\a\Dokumenty"), shortened from the left to fit a line.
fn folder_of(path: &str) -> String {
    let dir = path.rsplit_once('\\').map_or(path, |(d, _)| d);
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if !home.is_empty() && dir.to_lowercase().starts_with(&home.to_lowercase()) {
        return format!("~{}", &dir[home.len()..]);
    }
    dir.to_string()
}

fn file_row(file: &Shortcut, width: Length, sub: String, selected: bool) -> El {
    let (a, target) = (file.clone(), file.target.clone());
    pressable()
        .key(format!("file:{}", file.path))
        .on_click(move || start_file(&a))
        .on_context_menu(move |p| open_popup(Target::File(target.clone()), p.x, p.y))
        .s(move |s| row_style(s, width, 50.0, selected))
        .child(file_icon(file, FILE_ICON))
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(2))
                .child(nowrap(file.name.clone(), 12.5, ui::TEXT))
                .child(nowrap(sub, 11.0, ui::MUTED)),
        )
}

/// "Szukaj w plikach", "Szukaj w internecie": a glyph instead of an icon.
fn action_row(glyph: u32, text: String, sub: &str, selected: bool, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(move |s| row_style(s, Length::Pct(100.0), 48.0, selected))
        .child(
            view()
                .s(|s| {
                    s.w(ROW_ICON)
                        .h(ROW_ICON)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .shrink(0)
                })
                .child(fluent_glyph(glyph, 16.0, ui::MUTED)),
        )
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(1))
                .child(nowrap(text, 12.5, ui::TEXT))
                .child(nowrap(sub.to_string(), 11.0, ui::MUTED)),
        )
}

// ---------------------------------------------------------------- pages

fn home_page() -> El {
    let pinned = data::pinned();
    let mut pins = row().s(|s| s.wrap(true));
    if !data::apps_loaded() {
        pins = pins.child(empty_note("Wczytywanie aplikacji…"));
    } else if pinned.is_empty() {
        pins = pins.child(empty_note(
            "Nic nie jest przypięte. Kliknij aplikację prawym przyciskiem w „Wszystkie”, aby ją przypiąć.",
        ));
    } else {
        pins = pins.children(pinned.iter().map(tile));
    }
    let recent = data::recent();
    let now = now_ms();
    let mut files = row().s(|s| s.wrap(true).row_gap(2));
    if recent.is_empty() {
        files = files.child(empty_note("Brak ostatnio otwieranych plików."));
    } else {
        files = files.children(
            recent
                .iter()
                .take(6)
                .map(|f| file_row(f, Length::Pct(50.0), when(f.modified, now), false)),
        );
    }
    column()
        .s(|s| s.padding((4.0, PAD - 4.0)))
        .child(section_header(
            "Przypięte",
            Some(pill("Wszystkie", G_NEXT, false, || show_page(Page::All))),
        ))
        .child(pins)
        .child(view().s(|s| s.h(10)))
        .child(section_header("Ostatnie", None))
        .child(files)
}

fn all_page() -> El {
    let apps = data::apps();
    let mut out = column().s(|s| s.padding((4.0, PAD - 4.0))).child(section_header(
        "Wszystkie aplikacje",
        Some(pill("Wróć", G_BACK, true, || show_page(Page::Home))),
    ));
    if !data::apps_loaded() {
        return out.child(empty_note("Wczytywanie aplikacji…"));
    }
    let mut current = String::new();
    let mut group = row().s(|s| s.wrap(true));
    let mut groups = Vec::new();
    for app in apps.iter() {
        let l = data::letter(app);
        if l != current {
            if !current.is_empty() {
                groups.push((current.clone(), group));
            }
            current = l;
            group = row().s(|s| s.wrap(true));
        }
        group = group.child(app_row(app, Length::Pct(50.0), None, false, ROW_ICON));
    }
    if !current.is_empty() {
        groups.push((current, group));
    }
    for (letter, group) in groups {
        out = out.child(
            label(letter.clone(), 12, ui::BLUE)
                .key(format!("letter:{letter}"))
                .s(|s| {
                    s.weight(700)
                        .padding(crate::ui::Sides::all(0.0).left(10.0).top(10.0).bottom(4.0))
                }),
        );
        out = out.child(group.key(format!("group:{letter}")));
    }
    out
}

fn search_page(u: &Ui) -> El {
    let list = hits(&u.query);
    let selected = u.selected.min(list.len().saturating_sub(1));
    let now = now_ms();
    let mut out = column().s(|s| s.padding((4.0, PAD - 4.0)).gap(2));
    let mut last = "";
    for (i, hit) in list.iter().enumerate() {
        let section = match hit {
            Hit::App(_) => "Aplikacje",
            Hit::File(_) => "Pliki",
            _ => "Więcej",
        };
        if section != last {
            out = out.child(
                label(section, 12, ui::MUTED)
                    .key(format!("section:{section}"))
                    .s(|s| s.weight(650).padding((8.0, 10.0))),
            );
            last = section;
        }
        let on = i == selected;
        out = out.child(match hit {
            Hit::App(app) => app_row(
                app,
                Length::Pct(100.0),
                Some(if app.packaged() {
                    "Aplikacja ze Sklepu"
                } else {
                    "Aplikacja"
                }),
                on,
                FILE_ICON,
            ),
            Hit::File(f) => file_row(
                f,
                Length::Pct(100.0),
                format!("{} · {}", folder_of(&f.target), when(f.modified, now)),
                on,
            ),
            Hit::Files(q) => {
                let q2 = q.clone();
                action_row(
                    G_FOLDER,
                    format!("Szukaj w plikach: „{q}”"),
                    "Eksplorator plików",
                    on,
                    move || start(&data::search_files_uri(&q2)),
                )
            }
            Hit::Web(q) => {
                let q2 = q.clone();
                action_row(
                    G_WEB,
                    format!("Szukaj w internecie: „{q}”"),
                    "Google",
                    on,
                    move || start(&data::search_web_uri(&q2)),
                )
            }
        });
    }
    if !data::apps_loaded() {
        out = out.child(empty_note("Wczytywanie aplikacji…"));
    }
    out
}

// ---------------------------------------------------------------- frame

fn search_bar(u: &Ui) -> El {
    let field = input_with(
        SEARCH_ID,
        &u.query,
        "Wyszukaj aplikacje i pliki",
        InputOptions {
            on_submit: Some(Rc::new(|_| run_selected())),
            height: 42.0,
            font: 14.0,
            pad: 40.0,
            style: Some(
                Style::new()
                    .w(Length::Pct(100.0))
                    .radius(21)
                    .border_color("rgba(var(--ink),0.1)")
                    .focus(
                        StateStyle::new()
                            .bg("rgba(var(--ink),0.09)")
                            .border_color("rgba(var(--ink),0.16)"),
                    ),
            ),
            ..InputOptions::default()
        },
        set_query,
    );
    let mut bar = view()
        .s(|s| s.relative().padding((PAD - 6.0, PAD)).shrink(0))
        .child(field)
        .child(
            view()
                .s(|s| s.absolute().left(PAD + 15.0).top(PAD - 6.0 + 13.0).pointer_none())
                .child(fluent_glyph(G_SEARCH, 15.0, ui::MUTED)),
        );
    if !u.query.is_empty() {
        bar = bar.child(
            pressable()
                .on_click(clear_query)
                .s(|s| {
                    s.absolute()
                        .right(PAD + 7.0)
                        .top(PAD - 6.0 + 7.0)
                        .w(28)
                        .h(28)
                        .radius(14)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .cursor(Cursor::Pointer)
                        .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                })
                .child(fluent_glyph(G_CLEAR, 10.0, ui::MUTED)),
        );
    }
    bar
}

fn footer(u: &Ui) -> El {
    let name = data::user_name();
    let initials = data::initials(&name);
    let user = pressable()
        .on_click(|| start("ms-settings:yourinfo"))
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(10)
                .h(44)
                .padding((0.0, 10.0))
                .margin(crate::ui::Sides::all(0.0).left(-10.0))
                .radius(8)
                .min_w(0)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.07)"))
        })
        .child(
            view()
                .s(|s| {
                    s.w(32)
                        .h(32)
                        .radius(16)
                        .shrink(0)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .bg_css("linear-gradient(160deg, rgba(var(--ink),0.22), rgba(var(--ink),0.1))")
                        .border_width(1)
                        .border_color("rgba(var(--ink),0.12)")
                })
                .child(label(initials, 12, ui::TEXT).s(|s| s.weight(700))),
        )
        .child(nowrap(name, 13.0, ui::TEXT).s(|s| s.weight(600)));
    row()
        .s(|s| {
            s.h(68)
                .shrink(0)
                .padding((0.0, PAD))
                .align(Align::Center)
                .justify(Justify::Between)
                .bg("rgba(var(--ink),0.03)")
                .border_color("rgba(var(--ink),0.07)")
                .border_width(crate::ui::Sides::all(0.0).top(1.0))
        })
        .child(user)
        .child(
            row()
                .s(|s| s.gap(4).align(Align::Center))
                .child(glyph_button(G_FOLDER, "Eksplorator plików", false, || {
                    start("explorer.exe")
                }))
                .child(glyph_button(G_SETTINGS, "Ustawienia", false, || start("ms-settings:")))
                .child(glyph_button(G_POWER, "Zasilanie", u.power, || {
                    set_ui(|u| {
                        u.power = !u.power;
                        u.popup = None;
                    })
                })),
        )
}

/// One entry of the small menus (right-click, power).
fn popup_item(glyph: u32, text: &str, danger: bool, on_click: impl Fn() + 'static) -> El {
    let color = if danger { ui::DANGER } else { ui::TEXT };
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(12)
                .h(34)
                .padding((0.0, 12.0))
                .radius(6)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
        })
        .child(fluent_glyph(glyph, 14.0, color))
        .child(nowrap(text.to_string(), 12.5, color))
}

fn popup_box(items: Vec<El>) -> El {
    column()
        .on_click(|| {})
        .s(|s| {
            s.w(236)
                .padding(5)
                .gap(1)
                .radius(8)
                .bg(solid_background().as_str())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
                .shadow(shadow(0.0, 8.0, 24.0, "rgba(0,0,0,0.35)"))
                .transition(Prop::Opacity, 110.0, Easing::EaseOut)
                .transition(Prop::Transform, 150.0, Easing::EaseOut)
        })
        .motion_from(MotionValues::new().opacity(0).transform(Transform::scale(0.97)))
        .children(items)
}

fn app_popup(id: &str) -> Vec<El> {
    let Some(app) = data::app_by_id(id) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let pinned = data::pinned();
    let at = pinned.iter().position(|a| a.id.eq_ignore_ascii_case(id));
    let (i1, i2) = (id.to_string(), id.to_string());
    match at {
        Some(at) => {
            items.push(popup_item(G_UNPIN, "Odepnij od menu Start", false, move || {
                data::unpin(&i1);
                close_popups();
            }));
            if at > 0 {
                let (a, b) = (i2.clone(), i2.clone());
                items.push(popup_item(G_FIRST, "Przenieś na początek", false, move || {
                    data::move_pin(&a, i32::MIN);
                    close_popups();
                }));
                items.push(popup_item(G_LEFT, "Przenieś w lewo", false, move || {
                    data::move_pin(&b, -1);
                    close_popups();
                }));
            }
            if at + 1 < pinned.len() {
                let c = i2.clone();
                items.push(popup_item(G_RIGHT, "Przenieś w prawo", false, move || {
                    data::move_pin(&c, 1);
                    close_popups();
                }));
            }
        }
        None => items.push(popup_item(G_PIN, "Przypnij do menu Start", false, move || {
            data::pin(&i1);
            close_popups();
        })),
    }
    if !app.packaged() {
        let a = app.clone();
        items.push(popup_item(G_ADMIN, "Uruchom jako administrator", false, move || {
            launch_as_admin(&a.path());
            close_start_menu();
        }));
        let program = data::program_of(&app);
        if !program.is_empty() {
            items.push(popup_item(G_FOLDER, "Otwórz lokalizację pliku", false, move || {
                open_file_location(&program);
                close_start_menu();
            }));
        }
    }
    items
}

fn file_popup(target: &str) -> Vec<El> {
    let (a, b) = (target.to_string(), target.to_string());
    vec![
        popup_item(G_OPEN, "Otwórz", false, move || start(&a)),
        popup_item(G_FOLDER, "Otwórz lokalizację pliku", false, move || {
            open_file_location(&b);
            close_start_menu();
        }),
    ]
}

fn power_popup() -> Vec<El> {
    vec![
        popup_item(G_LOCK, "Zablokuj", false, || {
            close_start_menu();
            unsafe {
                let _ = windows::Win32::System::Shutdown::LockWorkStation();
            }
        }),
        popup_item(G_SIGN_OUT, "Wyloguj się", false, || {
            close_start_menu();
            sign_out();
        }),
        popup_item(G_SLEEP, "Uśpij", false, || {
            close_start_menu();
            sleep();
        }),
        popup_item(G_RESTART, "Uruchom ponownie", false, || {
            close_start_menu();
            crate::runtime::proc::run(&["shutdown.exe", "/r", "/t", "0"]);
        }),
        // Start's "Zamknij" keeps Fast Startup (a hybrid shutdown) when it is on.
        popup_item(G_POWER, "Zamknij", true, || {
            close_start_menu();
            crate::runtime::proc::run(&["shutdown.exe", "/s", "/hybrid", "/t", "0"]);
        }),
    ]
}

/// The small menu over the panel, and the catcher behind it that closes it.
fn overlay(u: &Ui) -> Option<El> {
    let (items, x, y) = if u.power {
        // Above the power button, at the footer's right.
        (
            power_popup(),
            WIDTH - PAD - 236.0 + 8.0,
            u.height - 68.0 - 4.0 - (5.0 * 35.0 + 10.0),
        )
    } else {
        let p = u.popup.as_ref()?;
        let items = match &p.target {
            Target::App(id) => app_popup(id),
            Target::File(path) => file_popup(path),
        };
        let h = items.len() as f32 * 35.0 + 10.0;
        (
            items,
            p.x.min(WIDTH - 236.0 - 8.0).max(8.0),
            (if p.y + h > u.height - 8.0 { p.y - h } else { p.y }).max(8.0),
        )
    };
    if items.is_empty() {
        return None;
    }
    Some(
        pressable()
            .on_click(close_popups)
            .on_context_menu(|_| close_popups())
            .s(|s| s.absolute().inset(0).z(5))
            .child(view().s(move |s| s.absolute().left(x).top(y)).child(popup_box(items))),
    )
}

fn panel() -> El {
    let u = ui();
    let body = if !u.query.trim().is_empty() {
        search_page(&u)
    } else if u.page == Page::All {
        all_page()
    } else {
        home_page()
    };
    let page_key = if !u.query.trim().is_empty() {
        "search"
    } else if u.page == Page::All {
        "all"
    } else {
        "home"
    };
    column()
        .id(PANEL_ID)
        .key(format!("start-panel-{}", u.opened))
        .on_size(|w, h| rt::post(move || resized(w, h)))
        .s(move |s| {
            s.align_self(Align::Start)
                .relative()
                .shrink(0)
                .w(WIDTH)
                .h(u.height)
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
                .transform(Transform::translate(0.0, 18.0)),
        )
        .child(search_bar(&u))
        .child(
            scroll()
                .key(format!("start-scroll-{page_key}"))
                .s(|s| s.flex(1).min_h(0))
                .child(body)
                .child(view().s(|s| s.h(12))),
        )
        .child(footer(&u))
        .child(overlay(&u))
}

fn flyout_view() -> El {
    view().child(panel())
}

/// The panel alone at its size, for offscreen captures: `what` is "home", "all" or "search:<text>".
#[cfg(debug_assertions)]
pub fn capture_view(what: &str) -> El {
    CAPTURE.with(|c| c.set(true));
    data::refresh_apps(refresh);
    data::refresh_recent(refresh);
    set_ui(|u| match what.split_once(':') {
        Some(("search", q)) => u.query = q.to_string(),
        _ if what == "all" => u.page = Page::All,
        _ if what == "power" => u.power = true,
        _ => {}
    });
    if let Some(q) = what.strip_prefix("search:") {
        set_input_value(SEARCH_ID, q);
    }
    view().s(|s| s.padding(8)).child(panel())
}

// ---------------------------------------------------------------- the window

fn resized(w: f32, h: f32) {
    let shown = with(|s| {
        s.size = (w, h);
        s.shown
    });
    if shown {
        place();
    }
}

/// Above the dock (never over it), centred on the Start button, kept on screen.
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
        if u.popup.is_some() || u.power {
            close_popups();
        } else if !u.query.is_empty() {
            clear_query();
        } else if u.page == Page::All {
            show_page(Page::Home);
        } else {
            close_start_menu();
        }
        return;
    }
    if vk == VK_UP.0 as u32 || vk == VK_DOWN.0 as u32 {
        let n = hits(&u.query).len();
        if n > 0 {
            let down = vk == VK_DOWN.0 as u32;
            set_ui(|u| {
                let at = u.selected.min(n - 1);
                u.selected = if down {
                    (at + 1).min(n - 1)
                } else {
                    at.saturating_sub(1)
                };
            });
        }
        return;
    }
    if vk == VK_RETURN.0 as u32 {
        run_selected();
        return;
    }
    // Typing anywhere in the menu types into the search.
    if let Some(w) = with(|s| s.window.clone()) {
        focus_id(&w, SEARCH_ID);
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
            height: HEIGHT as i32,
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
            crate::log::write(format_args!("[start-menu] {error}"));
            return None;
        }
    };
    window.on_key(on_key);
    // Light dismiss: the menu is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if active || !start_menu_open() || on_anchor() {
            return;
        }
        close_start_menu();
    });
    // The dock takes no activation: a press on it closes the menu here, except on the Start
    // button (that click's toggle puts it away).
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !start_menu_open() {
            return;
        }
        let anchor = with(|s| s.anchor.clone());
        if !anchor.is_empty() && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_start_menu();
    }));
    with(|s| s.window = Some(window.clone()));
    Some(window)
}

/// The Start button that opens this menu (its element id in the dock): the first Start widget
/// not set to Windows' own menu. None when every one uses Windows' menu, or there is none.
fn dock_start_anchor() -> Option<String> {
    crate::config::get(|c| {
        c.widgets
            .iter()
            .find(|w| w.kind == "start" && w.config.get("menu").and_then(|v| v.as_str()) != Some("windows"))
            .map(|w| format!("start-button:{}", w.id))
    })
}

/// The Win key, tapped alone: opens or closes the menu above that Start button.
fn on_win_key() {
    if let Some(anchor) = dock_start_anchor() {
        toggle_start_menu(&anchor);
    }
}

/// Lets the Win key open this menu while a Start button uses it (following the setting), creates
/// the window hidden and reads the apps and their icons ahead, so the first open shows
/// everything at once.
pub fn init_start_menu() {
    let follow = || crate::native::win_key::follow(dock_start_anchor().is_some(), on_win_key);
    follow();
    std::mem::forget(crate::config::on_config_changed(follow));
    if dock_start_anchor().is_none() {
        return;
    }
    let _ = window();
    rt::set_timeout(4000, || {
        data::refresh_apps(|| {
            warm_icons();
            refresh();
        });
        data::refresh_recent(|| {
            warm_icons();
            refresh();
        });
    });
}

/// Queues what the menu shows first (the pins and the recent files) to read in the background;
/// the other apps' icons are read when a list shows them.
fn warm_icons() {
    for app in data::pinned() {
        data::queue_icon(&app.path(), TILE_ICON, refresh);
    }
    for file in data::recent().iter().take(6) {
        let path = if file.target.is_empty() {
            &file.path
        } else {
            &file.target
        };
        data::queue_icon(path, FILE_ICON, refresh);
    }
}

/// Opens the menu above the Start button `anchor` (its element id in the dock), or closes it
/// when it is open from there already.
pub fn toggle_start_menu(anchor: &str) {
    if start_menu_open() && with(|s| s.anchor == anchor) {
        return close_start_menu();
    }
    open_start_menu(anchor);
}

pub fn open_start_menu(anchor: &str) {
    let Some(win) = window() else { return };
    hide_tip();
    data::refresh_apps(|| {
        warm_icons();
        refresh();
    });
    data::refresh_recent(|| {
        warm_icons();
        refresh();
    });
    // On the Start button's screen (the pointer may be on another one when the Win key opens it).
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
    // A short screen gets a shorter menu: the dock and a margin stay free.
    let room = (area.height as f32 / scale - 160.0).max(360.0);
    with(|s| {
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
        s.anchor = anchor.to_string();
    });
    set_input_value(SEARCH_ID, "");
    set_ui(|u| {
        *u = Ui {
            height: HEIGHT.min(room),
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
    // Opened by the Win key, the key went to another app, which keeps the foreground.
    if !win.is_focused() {
        take_foreground(win.hwnd());
    }
    focus_id(&win, SEARCH_ID);
    OPEN.with(|o| o.set(anchor.to_string()));
    recheck_fullscreen();
}

/// Over a full-screen app (a game) the dock is hidden; while this menu is open it comes back, as
/// Explorer's taskbar does under Windows' Start. Judged again after the menu opens or closes, as
/// the foreground may not change (the game can keep it).
fn recheck_fullscreen() {
    rt::set_timeout(0, || {
        for d in DockWindow::all() {
            d.check_fullscreen();
        }
    });
}

pub fn close_start_menu() {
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
        u.popup = None;
        u.power = false;
    });
    OPEN.with(|o| o.update_if_changed(|o| o.clear()));
    if shown {
        recheck_fullscreen();
    }
}

pub fn start_menu_open() -> bool {
    with(|s| s.shown)
}

/// Whether the menu is open from the Start button `anchor` (re-renders the caller when it changes).
pub fn open_from(anchor: &str) -> bool {
    OPEN.with(|o| *o.get() == anchor)
}

/// Development: opens the menu on screen (no dock), types, walks the results and closes it with
/// Esc through the window's own input path, printing what each step left. 0 when all held.
#[cfg(debug_assertions)]
pub fn live_test() -> i32 {
    crate::theme::follow_look();
    open_start_menu("start-test");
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
    let w = win.clone();
    rt::set_timeout(3000, move || {
        check("opens shown", start_menu_open());
        for c in "notat".chars() {
            w.simulate_char(c);
        }
        w.render_now();
        let u = ui();
        check(
            &format!("typing goes to the search (query {:?})", u.query),
            u.query == "notat",
        );
        let first = hits(&u.query).first().map(|h| format!("{h:?}")).unwrap_or_default();
        check(
            &format!("the first hit is Notatnik ({})", &first[..first.len().min(60)]),
            first.contains("Notatnik"),
        );
        w.simulate_key(VK_DOWN.0 as u32);
        check("Down moves the selection", ui().selected == 1);
        w.simulate_key(VK_UP.0 as u32);
        check("Up moves it back", ui().selected == 0);
        w.simulate_key(VK_ESCAPE.0 as u32);
        w.render_now();
        check("Esc clears the search", ui().query.is_empty());
        set_ui(|u| u.page = Page::All);
        w.simulate_key(VK_ESCAPE.0 as u32);
        check("Esc goes back from Wszystkie", ui().page == Page::Home);
        w.simulate_key(VK_ESCAPE.0 as u32);
        check("Esc closes the menu", !start_menu_open());
        let code = if fails.get() == 0 { 0 } else { 1 };
        rt::quit(code);
    });
    rt::run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_when() {
        let now = 1_795_000_000_000.0;
        assert_eq!(when(now - 10_000.0, now), "przed chwilą");
        assert_eq!(when(now - 25.0 * 60_000.0, now), "25 min temu");
    }

    #[test]
    fn folders_from_home() {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        assert_eq!(folder_of(&format!("{home}\\Dokumenty\\a.txt")), "~\\Dokumenty");
        assert_eq!(folder_of("D:\\x\\y.txt"), "D:\\x");
    }
}
