//! Port of `src/widgets/builtin/start.tsx`: the Start button.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::{Menu, MenuItem, show_dock_menu};
use crate::native::desktop::{open_run_dialog, open_start_menu, open_uri, sign_out, sleep, toggle_desktop};
use crate::native::shell::launch;
use crate::native::shell_events::{Follow, follow_foreground};
use crate::native::win32::{exe_path_of, foreground_window, from_key, key, window_pid};
use crate::services::taskbar_prefs::{self, dock_vertical};
use crate::theme::{darken, device_px, ui};
use crate::ui::store::Store;
use crate::ui::{Align, Easing, Fit, Justify, Prop, StateStyle, Transform, image, pressable, view};
use crate::widgets::magnify::{RowId, dock_index, dock_metrics, magnify_styles, magnifying};
use crate::widgets::ui::{axis_box, icon_hover, windows_highlight, windows_logo};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// Segoe Fluent Icons characters, as Windows draws these entries' icons.
mod glyph {
    pub const APPS: &str = "\u{E74C}";
    pub const POWER: &str = "\u{E7E8}";
    pub const RESTART: &str = "\u{E777}";
    pub const MOON: &str = "\u{E708}";
    pub const LOGOUT: &str = "\u{F3B1}";
    pub const TERMINAL: &str = "\u{E756}";
    pub const SHIELD: &str = "\u{EA18}";
    pub const MONITOR: &str = "\u{E7F8}";
    pub const DISK: &str = "\u{EDA2}";
    pub const NETWORK: &str = "\u{E968}";
    pub const BATTERY: &str = "\u{E83F}";
    pub const LIST: &str = "\u{E71D}";
    pub const CHIP: &str = "\u{E950}";
    pub const ACTIVITY: &str = "\u{E9D9}";
    pub const RUN: &str = "\u{E768}";
    pub const DESKTOP: &str = "\u{E7F4}";
}

/// The processes that draw the Start menu (and its search) on Windows 11.
fn is_start_host(hwnd: Option<windows::Win32::Foundation::HWND>) -> bool {
    let Some(h) = hwnd else { return false };
    let exe = exe_path_of(window_pid(h)).to_ascii_lowercase();
    ["\\searchhost.exe", "\\startmenuexperiencehost.exe", "\\searchapp.exe"]
        .iter()
        .any(|n| exe.ends_with(n))
}

thread_local! {
    /// Whether Start is open now: it re-renders the button's highlight.
    static START_OPEN: Store<bool> = Store::new(false);
    /// Whether the Start menu is, or just was, in front.
    static START: RefCell<Option<Rc<Follow>>> = const { RefCell::new(None) };
}

fn start_follow() -> Rc<Follow> {
    START.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(|| {
                START_OPEN.with(|o| o.set(is_start_host(foreground_window())));
                follow_foreground(
                    |h| is_start_host(Some(from_key(h))),
                    foreground_window().map(key),
                    Some(Box::new(|open| START_OPEN.with(|o| o.set(open)))),
                )
            })
            .clone()
    })
}

/// "#rrggbb" from what the user typed (with or without the #), or `fallback`.
fn hex_color(value: &str, fallback: &str) -> String {
    let v = value.trim().trim_start_matches('#');
    if v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{v}")
    } else {
        fallback.to_string()
    }
}

/// The Windows 11 Start logo's blue, light at the top-left to deep at the bottom-right.
const WIN11_GRADIENT: (&str, &str) = ("#5ccdf9", "#0a6cd4");

/// The Start button toggles Windows' Start menu. Clicking the dock closes an open Start menu
/// before this runs, so when Start was in front just before the click, the click only closes it.
fn toggle_windows_start() {
    let start = start_follow();
    if is_start_host(foreground_window()) || start.recently(500) {
        // Still open: the same SC_TASKLIST command closes it, as a second press of the Start button.
        if is_start_host(foreground_window()) {
            open_start_menu();
        }
        start.reset();
        return;
    }
    open_start_menu();
}

/// Runs shutdown.exe hidden (restart and shut down need its privilege handling).
fn run(args: &[&str]) {
    crate::runtime::proc::run(args);
}

fn item(label: &str, icon: &str, f: impl Fn() + 'static) -> MenuItem {
    MenuItem::new(label, f).icon(icon)
}

/// The Windows "power user" menu (Win+X), as right-clicking the Start button shows it.
pub fn show_start_menu() {
    let tools = vec![
        item("Zainstalowane aplikacje", glyph::APPS, || {
            launch("ms-settings:appsfeatures")
        }),
        item("Opcje zasilania", glyph::BATTERY, || launch("ms-settings:powersleep")),
        item("Podgląd zdarzeń", glyph::LIST, || launch("eventvwr.msc")),
        item("System", glyph::MONITOR, || launch("ms-settings:about")),
        item("Menedżer urządzeń", glyph::CHIP, || launch("devmgmt.msc")),
        item("Połączenia sieciowe", glyph::NETWORK, || {
            launch("ms-settings:network")
        }),
        item("Zarządzanie dyskami", glyph::DISK, || launch("diskmgmt.msc")),
        item("Zarządzanie komputerem", glyph::CHIP, || launch("compmgmt.msc")),
        item("Terminal", glyph::TERMINAL, || launch("wt.exe")),
        // The shell's "runas" verb: the UAC prompt.
        item("Terminal (administrator)", glyph::SHIELD, || {
            open_uri("wt.exe", None, "runas");
        }),
    ];
    let shell = vec![
        item("Menedżer zadań", glyph::ACTIVITY, || launch("taskmgr.exe")),
        item("Ustawienia", "settings", || launch("ms-settings:")),
        item("Eksplorator plików", "folder", || launch("explorer.exe")),
        item("Wyszukaj", "search", open_start_menu),
        item("Uruchom", glyph::RUN, open_run_dialog),
    ];
    // "Desligar ou sair" is a submenu on Windows; the dock menu lists its entries.
    let power = vec![
        item("Wyloguj się", glyph::LOGOUT, sign_out),
        item("Uśpij", glyph::MOON, sleep),
        item("Uruchom ponownie", glyph::RESTART, || {
            run(&["shutdown.exe", "/r", "/t", "0"])
        }),
        // Start's "Zamknij" keeps Fast Startup (a hybrid shutdown) when it is on.
        item("Zamknij", glyph::POWER, || {
            run(&["shutdown.exe", "/s", "/hybrid", "/t", "0"])
        })
        .danger(),
    ];
    let desktop = vec![item("Pulpit", glyph::DESKTOP, || {
        toggle_desktop();
    })];
    show_dock_menu(Menu {
        title: "Start".into(),
        subtitle: "Menu szybkiego łącza".into(),
        sections: vec![tools, shell, power, desktop],
        ..Default::default()
    });
}

fn default_config() -> Map<String, Value> {
    json!({
        "look": "windows", "logo": "windows", "image": "", "logoSize": "medium", "logoColor": "white",
        "logoHex": "", "cardColor": "graphite", "cardHex": "", "cardShape": "rounded",
        "animation": "windows", "openHighlight": true, "menu": "dock"
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn settings() -> Vec<Setting> {
    let s = |v: &Map<String, Value>, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    vec![
        Setting::choice("menu", "Menu Start", &[("dock", "WindowsBar"), ("windows", "Windows")]).describe(
            "WindowsBar: własne menu nad dockiem, w jego motywie; otwiera je też klawisz Windows. Windows: menu Start systemu.",
        ),
        Setting::choice("look", "Styl", &[("tile", "Karta"), ("windows", "Windows")])
            .describe("Windows: samo logo, jak przycisk Start w Windows 11. Karta: logo na kwadracie."),
        Setting::choice("logo", "Ikona", &[("windows", "Logo Windows"), ("image", "Własny obraz")]),
        Setting {
            key: "image",
            label: "Obraz".into(),
            description: Some("PNG, ICO, SVG, JPEG albo WebP. Bez obrazu: logo Windows.".into()),
            kind: crate::widgets::SettingKind::File {
                filters: vec![("Obrazy".into(), ["png", "ico", "svg", "jpg", "jpeg", "webp"].iter().map(|e| e.to_string()).collect())],
            },
            when: None,
        }
        .when(move |c| s(c, "logo") == "image"),
        Setting::choice("logoSize", "Rozmiar", &[("small", "Mały"), ("medium", "Średni"), ("large", "Duży"), ("max", "Maksymalny")]),
        Setting::choice(
            "logoColor",
            "Kolor logo",
            &[
                ("white", "Biały"),
                ("gradient", "Gradient Windows 11"),
                ("blue", "Niebieski Windows"),
                ("accent", "Kolor akcentu"),
                ("custom", "Własny"),
            ],
        )
        .when(move |c| s(c, "logo") != "image"),
        Setting::text("logoHex", "Własny kolor logo", "#ff8800", false)
            .describe("Szesnastkowo, np. #ff8800.")
            .when(move |c| s(c, "logo") != "image" && s(c, "logoColor") == "custom"),
        Setting::choice(
            "cardColor",
            "Tło karty",
            &[("graphite", "Grafit"), ("accent", "Kolor akcentu"), ("blue", "Niebieski"), ("glass", "Szkło"), ("custom", "Własne")],
        )
        .when(move |c| s(c, "look") != "windows"),
        Setting::text("cardHex", "Własny kolor karty", "#202020", false)
            .describe("Szesnastkowo, np. #202020.")
            .when(move |c| s(c, "look") != "windows" && s(c, "cardColor") == "custom"),
        Setting::choice("cardShape", "Kształt karty", &[("rounded", "Zaokrąglony"), ("square", "Kwadratowy"), ("circle", "Okrągły")])
            .when(move |c| s(c, "look") != "windows"),
        Setting::choice("animation", "Animacja", &[("windows", "Windows 11"), ("dock", "Aplikacje"), ("none", "Brak")]).describe(
            "Windows 11: jasne tło po najechaniu, a logo zmniejsza się po naciśnięciu, jak przycisk Start. Aplikacje: ten sam efekt co ikony aplikacji.",
        ),
        Setting::toggle("openHighlight", "Podświetlaj przy otwartym menu Start")
            .describe("Jasne tło za przyciskiem, gdy menu Start jest otwarte, jak w Windows 11."),
    ]
}

fn view_start(ctx: &Ctx) -> crate::ui::El {
    start_follow();
    // Same slot and icon size as the app icons, so it lines up with them.
    let magnify = magnify_styles(RowId::Dock, dock_index(ctx.instance_id(), 0), &dock_metrics());
    let c = ctx.config_map();
    let get = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let tile = get("look") != "windows";
    // Share of the icon box the logo fills; on the card it keeps a margin to the card's edge.
    let share = match (tile, get("logoSize").as_str()) {
        (true, "small") => 0.47,
        (true, "large") => 0.72,
        (true, "max") => 0.82,
        (true, _) => 0.6,
        (false, "small") => 0.6,
        (false, "large") => 0.88,
        (false, "max") => 1.0,
        (false, _) => 0.75,
    };
    let px = device_px(magnify.size as f64 * share, true) as f32;
    let accent = taskbar_prefs::with(|p| p.accent.clone());
    let color = match get("logoColor").as_str() {
        "blue" => "#4cc2ff".to_string(),
        "accent" => accent.clone(),
        "custom" => hex_color(&get("logoHex"), "#e9e9ee"),
        // "Biały": the theme's text colour, so the logo stays visible on light glass.
        _ => "var(--text)".to_string(),
    };
    let card = tile.then(|| match get("cardColor").as_str() {
        "accent" => format!("linear-gradient(160deg, {accent}, {})", darken(&accent, 0.3)),
        "blue" => "linear-gradient(160deg, #2b88e0, #0d4a99)".to_string(),
        "glass" => "rgba(var(--ink),0.1)".to_string(),
        "custom" => hex_color(&get("cardHex"), "#2a2a2f"),
        _ => "linear-gradient(160deg, #3a3a40, #1b1b1f)".to_string(),
    });
    let radius = if !tile {
        8.0
    } else {
        match get("cardShape").as_str() {
            "circle" => magnify.size / 2.0,
            "square" => device_px(3.0, false) as f32,
            _ => 8.0,
        }
    };
    // "Własny obraz": the picked file (PNG, ICO, SVG, JPEG or WebP); without one, the Windows logo.
    // The theme's icon pack may draw the Start button too (`@start`).
    let image_path = if get("logo") == "image" {
        get("image")
    } else {
        crate::theme_packs::icon_override("@start")
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    // Windows 11's Start button neither grows nor lifts: hovered it shows the plate, pressed the
    // logo shrinks and springs back. "dock" takes the app icons' hover and press effect instead.
    let animation = get("animation");
    let effect = if animation == "dock" || animation == "none" {
        animation.as_str()
    } else {
        "windows"
    };
    let plate_hover = effect == "windows" || (effect == "dock" && windows_highlight());
    let slot = ui::app::slot() as f32;
    let plate_w = ui::app::plate() as f32;
    let tile_h = ui::tile::height() as f32;
    let inset = (slot - plate_w) / 2.0;
    let vertical = dock_vertical();
    // The button's element id: the dock's own menu opens above it and leaves it alone on presses.
    let anchor = format!("start-button:{}", ctx.instance_id());
    let windows_menu = get("menu") == "windows";
    let open = c.get("openHighlight") != Some(&Value::Bool(false))
        && if windows_menu {
            START_OPEN.with(|o| o.value())
        } else {
            crate::menu::start_menu::open_from(&anchor)
        };
    let reach = ((ui::dock::height() - ui::tile::height()) / 2.0).max(0.0) as f32;
    let glyph = if image_path.is_empty() {
        windows_logo(
            px,
            Some(&color),
            (get("logoColor") == "gradient").then_some(WIN11_GRADIENT),
        )
    } else {
        // Decoded once off the UI thread at the device size; nothing shows until it is ready.
        let device = (px as f64 * crate::native::shell_icon::system_scale()).ceil() as u32;
        match crate::services::pictures::picture(&image_path, device, crate::ui::window::invalidate_all) {
            Some(pixels) => image(pixels, px, px, Fit::Contain).s(|s| s.radius(0)),
            None => view().s(|s| s.w(px).h(px)),
        }
    };
    let (w, h) = axis_box(slot, tile_h);
    let mut root = view()
        .id(anchor.clone())
        .s(|s| s.relative().w(w).h(h).shrink(0).group())
        .style(magnify.slot);
    if !magnifying() {
        // The plate behind the logo, where the taskbar draws an app's plate: on hover and while Start is open.
        root = root.child(view().s(|s| {
            let s = s.absolute();
            let s = if vertical {
                s.left(0).top(inset).w(tile_h).h(plate_w)
            } else {
                s.top(0).left(inset).w(plate_w).h(tile_h)
            };
            let s = s
                .radius(device_px(8.0, false))
                .bg(if open {
                    "rgba(var(--ink),0.08)"
                } else {
                    "rgba(var(--ink),0)"
                })
                .border_width(1)
                .border_color(if open {
                    "rgba(var(--ink),0.06)"
                } else {
                    "rgba(var(--ink),0)"
                })
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .transition(Prop::BorderColor, 120.0, Easing::EaseOut);
            if plate_hover && !open {
                s.group_hover(
                    StateStyle::new()
                        .bg("rgba(var(--ink),0.06)")
                        .border_color("rgba(var(--ink),0.04)"),
                )
            } else {
                s
            }
        }));
    }
    // The plate sits outside the pressed box, so a press shrinks the logo and leaves the plate in place.
    let press = if effect == "windows" {
        crate::ui::Style::new()
            .transition(Prop::Transform, 280.0, Easing::Spring)
            .active(StateStyle::new().transform(Transform::scale(0.85)))
    } else if effect == "dock" {
        icon_hover(true, true)
    } else {
        crate::ui::Style::new()
    };
    let mut logo_box = view()
        .s(|s| s.radius(radius).align(Align::Center).justify(Justify::Center))
        .style(magnify.icon);
    if let Some(card) = &card {
        logo_box = logo_box.s(|s| s.bg_css(card));
    }
    let button = pressable()
        .on_click(move || {
            if windows_menu {
                toggle_windows_start()
            } else {
                crate::menu::start_menu::toggle_start_menu(&anchor)
            }
        })
        .on_context_menu(|_| show_start_menu())
        // Over the bar's whole height (Fitts's law), centred on the slot.
        .s(|s| {
            let s = s.absolute();
            let s = if vertical {
                s.left(-reach).right(-reach).top(0).bottom(0)
            } else {
                s.top(-reach).bottom(-reach).left(0).right(0)
            };
            s.radius(10)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
        })
        .style(press)
        .child(
            // The slot's own box inside the taller press box; the logo grows up from its bottom edge.
            view()
                .s(|s| {
                    let s = s.absolute();
                    if vertical {
                        s.top(0).bottom(0).left(reach).w(tile_h)
                    } else {
                        s.left(0).right(0).top(reach).h(tile_h)
                    }
                })
                .child(view().style(magnify.boxed).child(logo_box.child(glyph))),
        );
    root.child(button)
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "start",
            name: "Start",
            description: "Otwiera menu Start: własne, nad dockiem, albo menu Windows.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, _| view_start(ctx),
    )
    .config(default_config)
    .settings(settings())
}
