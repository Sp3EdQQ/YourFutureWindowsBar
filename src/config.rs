//! Port of `src/config.ts`: the dock's settings, kept in `config.json` and live while it runs.
//!
//! Same JSON shape as the original (camelCase keys, `widgets[].config` free-form), so a config
//! from the TypeScript dock loads as is. This port keeps its own folder,
//! `%APPDATA%\windows-bar-rs`, so it never overwrites the original's; on first start it imports
//! `%APPDATA%\windows-bar\config.json` when that exists.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::rt;
use crate::util::{Listeners, Unsub, subscribe};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WidgetInstance {
    /// Unique per placed widget; several clocks can live on the dock at once.
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub config: Map<String, Value>,
    /// Where it stands: the dock's own row, the dock's second row, or the second bar. Not written
    /// for the dock's row, so a config without the new bars keeps its old shape.
    #[serde(default, skip_serializing_if = "WidgetPlace::is_main")]
    pub place: WidgetPlace,
}

impl WidgetInstance {
    pub fn new(id: &str, kind: &str) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            config: Map::new(),
            place: WidgetPlace::Main,
        }
    }
}

/// Where a widget stands: on the dock's row, on the dock's second row ("drugie piętro", away from
/// the screen edge), or on the second bar along the opposite screen edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetPlace {
    #[default]
    Main,
    Upper,
    Second,
}

impl WidgetPlace {
    pub fn is_main(&self) -> bool {
        *self == WidgetPlace::Main
    }
}

/// Lenient: a place this version does not know stands the widget on the dock's row, rather than
/// failing the whole widget list (and with it every widget) on one bad value.
impl<'de> Deserialize<'de> for WidgetPlace {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(d)?.as_str() {
            Some("upper") => WidgetPlace::Upper,
            Some("second") => WidgetPlace::Second,
            _ => WidgetPlace::Main,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HoverEffect {
    Zoom,
    Macos,
    Lift,
    Glow,
    Highlight,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlowColor {
    Accent,
    White,
    Blue,
    Purple,
    Green,
    Orange,
}

/// "floating": a centred pill above the screen edge. "full": a bar across the whole screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockMode {
    Floating,
    Full,
}

/// Where Start and the apps sit: following Windows' own taskbar alignment, or fixed. A floating
/// dock moves along its edge with it; the full bar keeps its place and moves its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockAlign {
    System,
    Center,
    Left,
    Right,
}

/// The screen edge the dock sits on: the Windows taskbar's, or one of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockEdgeChoice {
    System,
    Bottom,
    Left,
    Right,
}

/// The bar's size: the Windows taskbar's height, a preset, or the user's own (`barHeight`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockSize {
    System,
    Small,
    Medium,
    Large,
    Custom,
}

impl DockSize {
    /// The bar height of a preset, in logical px (before the scale).
    pub fn preset_height(self) -> Option<f64> {
        match self {
            DockSize::Small => Some(40.0),
            DockSize::Medium => Some(56.0),
            DockSize::Large => Some(64.0),
            DockSize::System | DockSize::Custom => None,
        }
    }
}

/// Auto-hide: off; "smart" hides while a window overlaps the dock's place (IntelliHide); "always"
/// hides until the pointer reaches the screen edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoHide {
    Off,
    Smart,
    Always,
}

/// Apps without room on the bar: behind the "•••" button in a grid, or scrolled into view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Overflow {
    Grid,
    Scroll,
}

/// What a surface is drawn with: translucent glass (a tinted gradient with a light rim and a
/// sheen along its top edge), a solid fill, or nothing at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Material {
    Glass,
    Solid,
    None,
}

/// Dark or light colours, or Windows' own mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

/// The user's own colour theme ("Własny", see `crate::theme_packs::derive`): a handful of
/// colours (`#rrggbb`) the rest of the palette is worked out from. It keeps its own light or dark
/// kind, whatever `theme_mode` says. A key missing or a colour that does not read falls back to
/// the default theme's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomTheme {
    /// Light colours: dark text on light glass.
    pub light: bool,
    pub accent: String,
    pub text: String,
    /// The bar's glass.
    pub dock: String,
    /// Menus, previews, cards and the settings window.
    pub surface: String,
}

impl Default for CustomTheme {
    fn default() -> Self {
        CustomTheme {
            light: false,
            accent: "#0a84ff".into(),
            text: "#f3f4f6".into(),
            dock: "#1b2029".into(),
            surface: "#252b37".into(),
        }
    }
}

/// The interface font: Inter (bundled, opentaskbar's) or Windows' Segoe UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiFont {
    Inter,
    Segoe,
}

/// A click on an app with several windows: its window list, or straight to the last one used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MultiWindowClick {
    List,
    Recent,
}

/// A named snapshot of the dock, as opentaskbar's DockProfile (see `crate::profiles`): every
/// setting of `DockConfig` but this machine's own (autostart, the profile list).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub settings: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockConfig {
    pub version: u32,
    pub widgets: Vec<WidgetInstance>,
    /// Reserve a strip at the bottom of the screen so maximized windows stop above the dock.
    /// Auto-hide leaves the strip to the apps: read it through `reserves_space`.
    pub reserve_space: bool,
    /// Hide the dock off its edge: never, over windows (IntelliHide) or always.
    pub auto_hide: AutoHide,
    /// Floating dock with reserved space: paint the strip in the colour of the app in front.
    pub strip_follows_app: bool,
    /// The original's "hide the Windows taskbar" switch. The dock now always replaces Windows'
    /// taskbar while it runs (restored on exit), so it is only kept for the file's shape.
    pub hide_native_taskbar: bool,
    /// A small dock on each other display, with the apps whose windows are there.
    pub secondary_docks: bool,
    /// The dock has a second row of widgets ("drugie piętro"), on its side away from the screen edge.
    pub two_rows: bool,
    /// A second bar of widgets along the screen edge opposite the dock's (at the top when the dock
    /// is at the bottom).
    pub second_bar: bool,
    pub mode: DockMode,
    /// How app icons react to the pointer.
    pub hover_effect: HoverEffect,
    /// Strength of the hover effect, in % of the default (25–200).
    pub hover_intensity: f64,
    /// Duration of the hover animation, in ms.
    pub hover_speed: f64,
    /// Colour of the glow effect: Windows' accent colour or a fixed one.
    pub glow_color: GlowColor,
    /// Icons sink a little while pressed.
    pub press_effect: bool,
    /// App, Start and tray icon size in % of the size that fits the bar height (70–130).
    pub icon_scale: f64,
    /// Height of the bar in logical px (40–80), or 0 for the Windows taskbar's height.
    pub bar_height: f64,
    /// Opacity of the bar's background, 0.2–1; icons and widgets stay opaque.
    pub opacity: f64,
    /// Live window previews when the pointer rests on an app icon.
    pub hover_preview: bool,
    /// Narrow desktop toggle at the right edge of the dock.
    pub show_desktop: bool,
    /// Gap between the dock and the bottom of the screen, in logical px.
    pub bottom_margin: f64,
    pub align: DockAlign,
    /// The screen edge: Windows' taskbar's, or the dock's own.
    pub dock_edge: DockEdgeChoice,
    /// Size preset; `Custom` (or `System` with a `barHeight`, from older settings) uses `barHeight`.
    pub dock_size: DockSize,
    /// The whole bar scaled, in % (75–150): its height, and with it the icons and tiles.
    pub dock_scale: f64,
    /// Corner radius of the floating dock, in logical px.
    pub corner_radius: f64,
    /// Space between widgets, in logical px.
    pub widget_gap: f64,
    /// Widgets side by side form one continuous card, with thin dividers.
    pub join_widgets: bool,
    /// The bar's material (its opacity is `opacity`).
    pub dock_material: Material,
    /// Glass bar only: its colour runs from lighter at the top to the theme's dock colour at the
    /// bottom, with a sheen along the top edge. Off: one flat colour, no sheen.
    pub dock_gradient: bool,
    /// The widgets' own tiles: none (on the bar, thin lines between them), glass, or solid cards.
    pub widget_material: Material,
    /// Menus, previews, tips and flyouts: glass or solid.
    pub menu_material: Material,
    pub ui_font: UiFont,
    /// The colour theme (crate::theme_packs): "default", a built-in theme's or bundled pack's id,
    /// "custom" (`custom_theme`) or "user:<folder>".
    pub theme: String,
    pub theme_mode: ThemeMode,
    /// The colours of the "custom" theme.
    pub custom_theme: CustomTheme,
    /// The strip's colour changes with the top-down gradient (off: at once).
    pub color_transition: bool,
    /// The small pill under the icon of a running app.
    pub running_indicator: bool,
    /// A faded copy behind the icon of an app with several windows.
    pub stacked_icons: bool,
    /// An app's icon bounces when the dock starts it.
    pub launch_bounce: bool,
    pub multi_window_click: MultiWindowClick,
    /// Apps without room on the bar: the "•••" grid, or scrolled into view.
    pub overflow: Overflow,
    /// How long the pointer rests on an icon before its preview opens, in ms.
    pub preview_delay: f64,
    /// Start with Windows (logon task); mirrored from Task Scheduler at startup.
    pub autostart: bool,
    /// Download new versions on their own. This port has no update feed: kept for the file's shape.
    pub auto_update: bool,
    /// Saved dock profiles, and the id of the one in use ("" when none is).
    pub profiles: Vec<Profile>,
    pub active_profile: String,
    /// Focus mode (see `crate::focus`): on this machine, not in a profile.
    pub focus_mode: bool,
    /// System-wide shortcuts: action id ("toggleDock", "search"…) to its keys ("Ctrl+Alt+D").
    pub hotkeys: std::collections::BTreeMap<String, String>,
    /// Keys this version does not know, kept so saving never drops them.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl DockConfig {
    /// The dock reserves its strip: asked for, and not hiding itself.
    pub fn reserves_space(&self) -> bool {
        self.reserve_space && self.auto_hide == AutoHide::Off
    }

    /// Where a widget shows now: a place whose row or bar is switched off falls back to the dock's
    /// own row (and comes back when it is switched on again).
    pub fn place_of(&self, w: &WidgetInstance) -> WidgetPlace {
        match w.place {
            WidgetPlace::Upper if self.two_rows => WidgetPlace::Upper,
            WidgetPlace::Second if self.second_bar => WidgetPlace::Second,
            _ => WidgetPlace::Main,
        }
    }
}

pub fn default_config() -> DockConfig {
    DockConfig {
        version: 1,
        reserve_space: true,
        auto_hide: AutoHide::Off,
        hide_native_taskbar: false,
        secondary_docks: false,
        two_rows: false,
        second_bar: false,
        strip_follows_app: true,
        mode: DockMode::Floating,
        hover_preview: true,
        show_desktop: true,
        opacity: 1.0,
        bar_height: 0.0,
        icon_scale: 100.0,
        hover_effect: HoverEffect::Zoom,
        hover_intensity: 100.0,
        hover_speed: 170.0,
        glow_color: GlowColor::Accent,
        press_effect: true,
        bottom_margin: 8.0,
        align: DockAlign::Center,
        dock_edge: DockEdgeChoice::System,
        dock_size: DockSize::System,
        dock_scale: 100.0,
        corner_radius: 18.0,
        widget_gap: 6.0,
        join_widgets: false,
        // Transparent: the icons and widgets stand on the screen without a bar behind them.
        dock_material: Material::None,
        dock_gradient: false,
        widget_material: Material::None,
        menu_material: Material::Glass,
        ui_font: UiFont::Inter,
        theme: "default".into(),
        theme_mode: ThemeMode::Dark,
        custom_theme: CustomTheme::default(),
        color_transition: true,
        running_indicator: true,
        stacked_icons: true,
        launch_bounce: true,
        multi_window_click: MultiWindowClick::List,
        overflow: Overflow::Grid,
        preview_delay: 450.0,
        autostart: false,
        auto_update: true,
        profiles: Vec::new(),
        active_profile: String::new(),
        focus_mode: false,
        hotkeys: std::collections::BTreeMap::new(),
        // A fresh install: Start, the apps, the music, then the tray, network and volume, and the
        // clock, as on Windows' own taskbar.
        widgets: vec![
            WidgetInstance::new("start-1", "start"),
            WidgetInstance::new("apps-1", "apps"),
            WidgetInstance::new("media-1", "now-playing"),
            WidgetInstance::new("tray-1", "tray"),
            WidgetInstance::new("tray-status-1", "tray-status"),
            WidgetInstance::new("tray-clock-1", "tray-clock"),
        ],
        extra: Map::new(),
    }
}

/// `%APPDATA%\windows-bar-rs` (the original's `appConfigDirectory("windows-bar")` is `%APPDATA%\windows-bar`).
pub fn config_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| appdata().join("windows-bar-rs"))
}

fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        home.join("AppData").join("Roaming")
    })
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// The original's merge, `{ ...defaultConfig(), ...parsed, version: 1 }`, with types checked: a
/// key holding the wrong type falls back to its default instead of failing the whole file.
pub fn from_value(parsed: Value) -> DockConfig {
    let Ok(Value::Object(mut base)) = serde_json::to_value(default_config()) else {
        return default_config();
    };
    let Value::Object(user) = parsed else {
        return default_config();
    };
    let mut merged = base.clone();
    for (k, v) in &user {
        merged.insert(k.clone(), v.clone());
    }
    let config = match serde_json::from_value::<DockConfig>(Value::Object(merged)) {
        Ok(config) => config,
        Err(_) => {
            for (k, v) in user {
                let mut trial = base.clone();
                trial.insert(k.clone(), v.clone());
                if serde_json::from_value::<DockConfig>(Value::Object(trial)).is_ok() {
                    base.insert(k, v);
                } else {
                    elog!("[config] ignoring {k}: wrong type");
                }
            }
            serde_json::from_value(Value::Object(base)).unwrap_or_else(|_| default_config())
        }
    };
    DockConfig { version: 1, ..config }
}

fn read(path: &std::path::Path) -> Option<DockConfig> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(value) => Some(from_value(value)),
        Err(error) => {
            elog!("[config] could not read {}: {error}", path.display());
            None
        }
    }
}

fn load() -> DockConfig {
    let path = config_path();
    if path.exists() {
        return read(&path).unwrap_or_else(default_config);
    }
    // First start of the port: take the TypeScript dock's settings along.
    let legacy = appdata().join("windows-bar").join("config.json");
    if legacy.exists()
        && let Some(config) = read(&legacy)
    {
        elog!("[config] imported {}", legacy.display());
        return config;
    }
    default_config()
}

thread_local! {
    static CONFIG: RefCell<Option<DockConfig>> = const { RefCell::new(None) };
    static CHANGED: Listeners<()> = Listeners::default();
    static SAVED: Listeners<()> = Listeners::default();
    static SAVE_TIMER: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
}

/// Loads the file; call once on the UI thread before anything reads the configuration.
pub fn init() {
    CONFIG.with(|c| *c.borrow_mut() = Some(load()));
}

/// Reads the live configuration.
pub fn get<R>(f: impl FnOnce(&DockConfig) -> R) -> R {
    CONFIG.with(|c| {
        let mut slot = c.borrow_mut();
        f(slot.get_or_insert_with(load))
    })
}

/// A copy of the live configuration.
pub fn snapshot() -> DockConfig {
    get(Clone::clone)
}

/// Changes the live configuration (the original's `config.x = y`): listeners re-render.
/// Call `save_config` to persist.
pub fn update(f: impl FnOnce(&mut DockConfig)) {
    let changed = CONFIG.with(|c| {
        let mut slot = c.borrow_mut();
        let config = slot.get_or_insert_with(load);
        let before = config.clone();
        f(config);
        *config != before
    });
    if changed {
        CHANGED.with(|l| l.emit(&()));
    }
}

/// Runs `f` whenever the live configuration changes; returns the unsubscribe function.
pub fn on_config_changed(f: impl Fn() + 'static) -> Unsub {
    subscribe(&CHANGED, move |_| f())
}

/// Runs `f` each time the configuration is changed and saved; returns the unsubscribe function.
pub fn on_config_saved(f: impl Fn() + 'static) -> Unsub {
    subscribe(&SAVED, move |_| f())
}

/// Tells the saved-listeners, then writes the file 250 ms later (a slider drag writes once).
pub fn save_config() {
    SAVED.with(|l| l.emit(&()));
    SAVE_TIMER.with(rt::clear_slot);
    let id = rt::set_timeout(250, || {
        SAVE_TIMER.with(|t| t.set(None));
        write_now();
    });
    SAVE_TIMER.with(|t| t.set(Some(id)));
}

/// Writes a pending save at once (before the process exits).
pub fn flush() {
    if SAVE_TIMER.with(|t| t.take()).is_some_and(|id| {
        rt::clear(id);
        true
    }) {
        write_now();
    }
}

fn write_now() {
    let json = get(serde_json::to_string_pretty);
    let result = json.map_err(std::io::Error::other).and_then(|json| {
        std::fs::create_dir_all(config_dir())?;
        std::fs::write(config_path(), json)
    });
    if let Err(error) = result {
        elog!("[config] could not save: {error}");
    }
}

/// `${type}-${Date.now().toString(36)}${3 random base-36 digits}`.
pub fn new_instance_id(kind: &str) -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let random = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(millis);
        h.finish() % (36 * 36 * 36)
    };
    let mut tail = base36(random);
    while tail.len() < 3 {
        tail.insert(0, '0');
    }
    format!("{kind}-{}{tail}", base36(millis))
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_round_trip() {
        let value = serde_json::to_value(default_config()).unwrap();
        assert_eq!(value["hoverEffect"], "zoom");
        assert_eq!(value["widgets"][0]["type"], "start");
        assert_eq!(value["dockMaterial"], "none");
        assert_eq!(value["dockGradient"], false);
        assert_eq!(from_value(value), default_config());
    }

    #[test]
    fn dock_gradient_defaults_to_off() {
        assert!(!from_value(json!({ "dockMaterial": "glass" })).dock_gradient);
        assert!(from_value(json!({ "dockMaterial": "glass", "dockGradient": true })).dock_gradient);
    }

    #[test]
    fn merge_keeps_user_values_unknown_keys_and_skips_bad_types() {
        let config = from_value(json!({
            "version": 7,
            "opacity": 0.5,
            "mode": "full",
            "cornerRadius": "big",
            "stripeKey": "rk_test",
            "widgets": [{ "id": "a", "type": "apps", "config": { "x": 1 } }]
        }));
        assert_eq!(config.version, 1);
        assert_eq!(config.opacity, 0.5);
        assert_eq!(config.mode, DockMode::Full);
        assert_eq!(config.corner_radius, 18.0);
        assert_eq!(config.extra["stripeKey"], "rk_test");
        assert_eq!(config.widgets[0].config["x"], 1);
    }

    #[test]
    fn widget_places_round_trip_and_fall_back() {
        let config = from_value(json!({
            "twoRows": true,
            "widgets": [
                { "id": "a", "type": "clock" },
                { "id": "b", "type": "clock", "place": "upper" },
                { "id": "c", "type": "clock", "place": "second" },
                { "id": "d", "type": "clock", "place": "attic" }
            ]
        }));
        let places: Vec<WidgetPlace> = config.widgets.iter().map(|w| w.place).collect();
        assert_eq!(
            places,
            [
                WidgetPlace::Main,
                WidgetPlace::Upper,
                WidgetPlace::Second,
                WidgetPlace::Main
            ]
        );
        // The second bar is off: its widget shows on the dock's row.
        assert_eq!(config.place_of(&config.widgets[1]), WidgetPlace::Upper);
        assert_eq!(config.place_of(&config.widgets[2]), WidgetPlace::Main);
        let value = serde_json::to_value(&config).unwrap();
        assert!(value["widgets"][0].get("place").is_none());
        assert_eq!(value["widgets"][1]["place"], "upper");
        assert_eq!(value["widgets"][2]["place"], "second");
    }

    #[test]
    fn custom_theme_fills_in_missing_colours() {
        let config = from_value(json!({ "customTheme": { "accent": "#ff0000", "light": true } }));
        assert_eq!(config.custom_theme.accent, "#ff0000");
        assert!(config.custom_theme.light);
        assert_eq!(config.custom_theme.text, CustomTheme::default().text);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["customTheme"]["surface"], "#252b37");
    }

    #[test]
    fn instance_ids_look_like_the_original() {
        let id = new_instance_id("clock");
        assert!(id.starts_with("clock-"));
        assert!(id.len() > "clock-".len() + 3);
    }
}
