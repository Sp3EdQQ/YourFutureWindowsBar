//! Colour themes, as opentaskbar's theme packs restyle it. The default is opentaskbar's own dark
//! palette ("Aurora"). Six packs come with opentaskbar under the MIT licence and are bundled here
//! in `assets/themes`: Catppuccin Mocha, Gruvbox Material, Nord, Prism, Solarized and Tokyo Night.
//!
//! The dock's own built-in themes (`BUILT_IN`) and the user's "Własny" theme are each made from a
//! few colours (`Seeds`: accent, text, the bar's glass, the surface of menus and windows, light or
//! dark); `derive` works out the rest of the palette from them, keeping the text readable.
//!
//! The user's own themes live in `%APPDATA%\windows-bar-rs\themes\<name>\`, in opentaskbar's format
//! (so its themes work here too): `theme.json` (name, author, `preserveOriginalIcons`), an optional
//! `widgets\pack.json` with colour tokens and an optional `icons\pack.json` icon pack. The icon pack
//! maps apps to images (by AppUserModelID, package name, full path, file name or name; `@start`,
//! `@recyclebin`), takes `<exe name>.png` without a mapping, and can set a fallback plate (Leaf, Petal,
//! Rounded, Circle) that apps without an image are drawn on, so the whole dock matches.
//!
//! A pack's tokens (its `tokens`, then its `dark` ones) recolour the text, the accent, the bar's
//! glass, rim and sheen, the popups, the widget surfaces and the settings window. The user's
//! materials and opacity still decide how much of each surface shows, as in opentaskbar. Text
//! and accent reach every view through the colour variables `var(--text)`, `var(--muted)`,
//! `var(--faint)` and `var(--accent)` (see `ui::color::set_var`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::ui::color::{Color, set_var};

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub id: &'static str,
    pub name: String,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub accent: Color,
    /// The bar's glass, top to bottom, without alpha: the material and opacity set that.
    pub dock: Vec<Color>,
    /// The bar's 1 px rim, alpha included.
    pub rim: Color,
    /// The sheen along the bar's top edge, top down, alpha included.
    pub sheen: Vec<Color>,
    /// Menus, previews, tips and flyouts, alpha included.
    pub popup: Color,
    /// Widgets with a glass surface: fill, hover and outline.
    pub card: Color,
    pub card_hover: Color,
    pub card_stroke: Color,
    /// The hover wash of a widget without a surface.
    pub hover: Color,
    /// The settings window's surface, without alpha.
    pub settings: Color,
    /// Light colours: dark text on light glass.
    pub light: bool,
    /// What washes, dividers and outlines are drawn with: white on dark, black on light.
    pub ink: Color,
    /// Solid cards ("Karty"), their hover, meter tracks, input fields, deep wells.
    pub card_solid: Color,
    pub card_solid_hover: Color,
    pub track: Color,
    pub field: Color,
    pub well: Color,
    /// The glass's opacity at the top and the bottom of the bar (before the user's opacity).
    pub glass: (f32, f32),
}

/// Bundled packs: (id, theme.json, pack.json).
const PACKS: [(&str, &str, &str); 6] = [
    (
        "catppuccin",
        include_str!("../assets/themes/catppuccin/theme.json"),
        include_str!("../assets/themes/catppuccin/pack.json"),
    ),
    (
        "gruvbox",
        include_str!("../assets/themes/gruvbox/theme.json"),
        include_str!("../assets/themes/gruvbox/pack.json"),
    ),
    (
        "nord",
        include_str!("../assets/themes/nord/theme.json"),
        include_str!("../assets/themes/nord/pack.json"),
    ),
    (
        "prism",
        include_str!("../assets/themes/prism/theme.json"),
        include_str!("../assets/themes/prism/pack.json"),
    ),
    (
        "solarized",
        include_str!("../assets/themes/solarized/theme.json"),
        include_str!("../assets/themes/solarized/pack.json"),
    ),
    (
        "tokyo-night",
        include_str!("../assets/themes/tokyo-night/theme.json"),
        include_str!("../assets/themes/tokyo-night/pack.json"),
    ),
];

/// Where an app's fallback plate keeps its square corner(s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlateShape {
    Leaf,
    Petal,
    Rounded,
    Circle,
}

/// The plate apps without an image of their own are drawn on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plate {
    pub shape: PlateShape,
    pub sharp: Corner,
    /// Corner radius as a fraction of the icon size, 0–0.5.
    pub radius: f32,
    /// None: a pale tint of the icon itself.
    pub background: Option<Color>,
    /// The icon's size on the plate, 0.2–1.
    pub scale: f32,
}

/// A theme's icon pack.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconPack {
    pub dir: PathBuf,
    /// Lower-cased key to image path (inside `dir`).
    pub map: HashMap<String, PathBuf>,
    pub plate: Option<Plate>,
}

/// A user theme read from disk.
#[derive(Clone, Debug, PartialEq)]
struct UserTheme {
    palette: Palette,
    icons: Option<IconPack>,
}

thread_local! {
    static ACTIVE: RefCell<Palette> = RefCell::new(default_palette());
    static ACTIVE_ICONS: RefCell<Option<IconPack>> = const { RefCell::new(None) };
    /// The user's themes as last read (`reload_user_themes`).
    static USER: RefCell<Option<Vec<UserTheme>>> = const { RefCell::new(None) };
}

/// `%APPDATA%\windows-bar-rs\themes`, where the user's themes live.
pub fn user_dir() -> PathBuf {
    crate::config::config_dir().join("themes")
}

/// Reads the user's themes again (the themes page's "Odśwież", and the first use).
pub fn reload_user_themes() {
    USER.with(|u| *u.borrow_mut() = Some(read_user_themes(&user_dir())));
}

fn user_themes() -> Vec<UserTheme> {
    if USER.with(|u| u.borrow().is_none()) {
        reload_user_themes();
    }
    USER.with(|u| u.borrow().clone().unwrap_or_default())
}

fn read_user_themes(dir: &Path) -> Vec<UserTheme> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<UserTheme> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| read_user_theme(&e.path()))
        .collect();
    out.sort_by_key(|t| t.palette.name.to_lowercase());
    out
}

fn read_user_theme(dir: &Path) -> Option<UserTheme> {
    let folder = dir.file_name()?.to_string_lossy().to_string();
    let theme_json = std::fs::read_to_string(dir.join("theme.json")).unwrap_or_else(|_| "{}".into());
    let pack_json = std::fs::read_to_string(dir.join("widgets").join("pack.json")).unwrap_or_else(|_| "{}".into());
    // A user theme's id lives as long as the program: the few there are, leaked once per read.
    let id: &'static str = Box::leak(format!("user:{folder}").into_boxed_str());
    let mut palette = pack_palette(id, &theme_json, &pack_json, is_light())?;
    if palette.name == id {
        palette.name = folder.clone();
    }
    let theme: Value = serde_json::from_str(&strip_jsonc(&theme_json)).unwrap_or(Value::Null);
    let preserve = theme
        .get("preserveOriginalIcons")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let icons = if preserve {
        None
    } else {
        read_icon_pack(&dir.join("icons"))
    };
    Some(UserTheme { palette, icons })
}

/// `icons\pack.json` and the images beside it; None without either.
fn read_icon_pack(dir: &Path) -> Option<IconPack> {
    if !dir.is_dir() {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    let mut pack = IconPack {
        dir: root.clone(),
        ..IconPack::default()
    };
    if let Ok(text) = std::fs::read_to_string(dir.join("pack.json"))
        && let Ok(json) = serde_json::from_str::<Value>(&strip_jsonc(&text))
    {
        if let Some(Value::Object(icons)) = json.get("icons") {
            for (key, value) in icons {
                // A path that leads outside the icons folder is ignored.
                if let Some(rel) = value.as_str()
                    && let Ok(path) = root.join(rel).canonicalize()
                    && path.starts_with(&root)
                {
                    pack.map.insert(key.to_lowercase(), path);
                }
            }
        }
        if let Some(f) = json.get("fallback") {
            pack.plate = read_plate(f);
        }
    }
    Some(pack)
}

fn read_plate(f: &Value) -> Option<Plate> {
    let shape = match f.get("shape").and_then(Value::as_str)?.to_ascii_lowercase().as_str() {
        "leaf" => PlateShape::Leaf,
        "petal" => PlateShape::Petal,
        "rounded" => PlateShape::Rounded,
        "circle" => PlateShape::Circle,
        _ => return None,
    };
    let sharp = match f
        .get("sharpCorner")
        .and_then(Value::as_str)
        .unwrap_or("TopRight")
        .to_ascii_lowercase()
        .as_str()
    {
        "topleft" => Corner::TopLeft,
        "bottomleft" => Corner::BottomLeft,
        "bottomright" => Corner::BottomRight,
        _ => Corner::TopRight,
    };
    let num = |k: &str, d: f32| f.get(k).and_then(Value::as_f64).map(|v| v as f32).unwrap_or(d);
    let background = f
        .get("background")
        .and_then(Value::as_str)
        .filter(|s| !s.eq_ignore_ascii_case("auto"))
        .and_then(argb);
    Some(Plate {
        shape,
        sharp,
        radius: num("cornerRadius", 0.5).clamp(0.0, 0.5),
        background,
        scale: num("iconScale", 0.64).clamp(0.2, 1.0),
    })
}

/// The icon pack's image for an app (`exe`: a path or `shell:AppsFolder\<AUMID>`), or for a
/// special item (`@start`, `@recyclebin`, `@recyclebin-full`).
pub fn icon_override(exe: &str) -> Option<PathBuf> {
    ACTIVE_ICONS.with(|p| {
        let p = p.borrow();
        let pack = p.as_ref()?;
        let lower = exe.to_lowercase();
        let mut keys: Vec<String> = Vec::new();
        if let Some(aumid) = lower.strip_prefix("shell:appsfolder\\") {
            keys.push(aumid.to_string());
            keys.push(aumid.split('_').next().unwrap_or(aumid).to_string());
        } else if lower.starts_with('@') {
            keys.push(lower.clone());
        } else {
            keys.push(lower.clone());
            let file = Path::new(&lower).file_name().map(|f| f.to_string_lossy().to_string());
            if let Some(file) = file {
                keys.push(file.clone());
                keys.push(file.rsplit_once('.').map_or(file.clone(), |(n, _)| n.to_string()));
            }
        }
        for k in &keys {
            if let Some(path) = pack.map.get(k) {
                return Some(path.clone());
            }
        }
        // An image named after the program, in the icons folder or its icons\ subfolder.
        let name = keys.last()?;
        [
            pack.dir.join(format!("{name}.png")),
            pack.dir.join("icons").join(format!("{name}.png")),
        ]
        .into_iter()
        .find(|p| p.is_file())
    })
}

/// The active icon pack's fallback plate, if it has one.
pub fn plate() -> Option<Plate> {
    ACTIVE_ICONS.with(|p| p.borrow().as_ref().and_then(|p| p.plate))
}

fn rgb(hex: u32) -> Color {
    Color::rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0)
}

fn rgba(hex: u32, a: f32) -> Color {
    rgb(hex).with_alpha(a)
}

/// opentaskbar's default dark palette (Design/Palettes/Dark.xaml).
pub fn default_palette() -> Palette {
    Palette {
        id: "default",
        name: "Domyślny".into(),
        text: rgb(0xf3f4f6),
        muted: rgb(0xaab2c0),
        faint: rgb(0x7c8698),
        accent: rgb(0x0a84ff),
        dock: vec![rgb(0x2b313e), rgb(0x1b2029)],
        rim: rgba(0xffffff, 0.13),
        sheen: vec![
            rgba(0xffffff, 0.25),
            rgba(0xffffff, 0.10),
            rgba(0xffffff, 0.024),
            rgba(0xffffff, 0.0),
        ],
        popup: rgba(0x252b37, 0.97),
        card: rgba(0xffffff, 0.035),
        card_hover: rgba(0xffffff, 0.09),
        card_stroke: rgba(0xffffff, 0.07),
        hover: rgba(0xffffff, 0.13),
        settings: rgb(0x1b2029),
        light: false,
        ink: rgb(0xffffff),
        card_solid: rgb(0x1c1c1f),
        card_solid_hover: rgb(0x252529),
        track: rgb(0x2c2c30),
        field: rgb(0x1c1c1c),
        well: rgb(0x0c0c0e),
        glass: (0.63, 0.69),
    }
}

/// opentaskbar's light palette (Design/Palettes/Light.xaml).
pub fn light_palette() -> Palette {
    Palette {
        id: "default",
        name: "Domyślny".into(),
        text: rgb(0x1b1b1b),
        muted: rgb(0x61666e),
        faint: rgba(0x61666e, 0.75),
        accent: rgb(0x0369a1),
        dock: vec![rgb(0xffffff), rgb(0xf3f3f3)],
        rim: rgba(0x000000, 0.10),
        sheen: vec![
            rgba(0xffffff, 0.27),
            rgba(0xffffff, 0.08),
            rgba(0xffffff, 0.02),
            rgba(0xffffff, 0.0),
        ],
        popup: rgba(0xffffff, 0.97),
        card: rgba(0x000000, 0.04),
        card_hover: rgba(0x000000, 0.09),
        card_stroke: rgba(0x000000, 0.07),
        hover: rgba(0x162038, 0.07),
        settings: rgb(0xf3f3f3),
        light: true,
        ink: rgb(0x000000),
        card_solid: rgb(0xffffff),
        card_solid_hover: rgb(0xf0f0f2),
        track: rgb(0xdcdde2),
        field: rgb(0xffffff),
        well: rgb(0xe8e9ee),
        glass: (0.72, 0.78),
    }
}

/// The id of the user's own theme, made from `config.custom_theme`.
pub const CUSTOM: &str = "custom";

/// The few colours a theme is made from; `derive` works out the rest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seeds {
    /// Light colours: dark text on light glass, black washes and dividers.
    pub light: bool,
    pub accent: Color,
    pub text: Color,
    /// The bar's glass (the bottom of its gradient).
    pub dock: Color,
    /// The top of the bar's gradient; None: a shade lighter than `dock`.
    pub dock_top: Option<Color>,
    /// Menus, previews, cards and the settings window.
    pub surface: Color,
}

/// A built-in theme's colours in one mode, as hex.
struct Tones {
    accent: u32,
    text: u32,
    dock: u32,
    dock_top: Option<u32>,
    surface: u32,
}

/// A built-in theme: its dark and light colours. `strong`: high contrast (brighter secondary
/// text, solid outlines); `glass`: a denser bar than the usual 63–69 %.
struct BuiltIn {
    id: &'static str,
    name: &'static str,
    dark: Tones,
    light: Tones,
    strong: bool,
    glass: Option<(f32, f32)>,
}

const fn tones(accent: u32, text: u32, dock: u32, surface: u32) -> Tones {
    Tones {
        accent,
        text,
        dock,
        dock_top: None,
        surface,
    }
}

const fn graded(accent: u32, text: u32, dock_top: u32, dock: u32, surface: u32) -> Tones {
    Tones {
        accent,
        text,
        dock,
        dock_top: Some(dock_top),
        surface,
    }
}

const fn theme(id: &'static str, name: &'static str, dark: Tones, light: Tones) -> BuiltIn {
    BuiltIn {
        id,
        name,
        dark,
        light,
        strong: false,
        glass: None,
    }
}

/// The dock's own themes. Each accent carries white text (3:1 at least) and reads as text on its
/// theme's surfaces; the tests check every one.
const BUILT_IN: [BuiltIn; 12] = [
    theme(
        "grafit",
        "Grafit",
        tones(0xd9622b, 0xf2f2f2, 0x232325, 0x2c2c2e),
        tones(0xb84a12, 0x1d1d1f, 0xececec, 0xfafafa),
    ),
    theme(
        "fiord",
        "Fiord",
        tones(0x4f93d0, 0xe6edf5, 0x1f2631, 0x2a3240),
        tones(0x2f6ea8, 0x1c2430, 0xe6ebf2, 0xf7f9fc),
    ),
    theme(
        "sepia",
        "Sepia",
        tones(0xc2702a, 0xf1e6d6, 0x251f19, 0x332b23),
        tones(0xa0561b, 0x3a2c1e, 0xede2cf, 0xfaf3e7),
    ),
    theme(
        "las",
        "Las",
        tones(0x3f9e62, 0xe3efe6, 0x18241d, 0x233229),
        tones(0x2b7a48, 0x17261c, 0xe2ede5, 0xf6faf7),
    ),
    theme(
        "fiolet",
        "Fiolet",
        tones(0x8a63d2, 0xefe9fb, 0x201b2c, 0x2d263d),
        tones(0x6b45b5, 0x241b36, 0xebe5f6, 0xfaf8fe),
    ),
    theme(
        "glebia",
        "Głębia",
        tones(0x1e9aa5, 0xe2f4f6, 0x0d2126, 0x15303a),
        tones(0x137784, 0x0f2a30, 0xe0eff2, 0xf5fbfc),
    ),
    theme(
        "zar",
        "Żar",
        tones(0xdb5247, 0xf6e9e7, 0x241a1a, 0x332626),
        tones(0xb3322a, 0x2e1b19, 0xf4e6e3, 0xfdf7f6),
    ),
    theme(
        "pastel",
        "Pastel",
        tones(0xc76ba8, 0xf5eefa, 0x26212b, 0x332c3a),
        tones(0xa64d8c, 0x2e2638, 0xf2ecf7, 0xfdfbff),
    ),
    theme(
        "neon",
        "Neon",
        graded(0xd63ad6, 0xf0ecff, 0x1f1830, 0x121019, 0x1b1829),
        tones(0xa020a0, 0x1e1630, 0xefeafc, 0xfdfcff),
    ),
    theme(
        "zmierzch",
        "Zmierzch",
        graded(0xe0703a, 0xf7ebe6, 0x46283f, 0x2a1c30, 0x33243a),
        graded(0xb9541f, 0x2d1d2a, 0xf1e4f3, 0xf5e7e2, 0xfdf8f6),
    ),
    BuiltIn {
        id: "atrament",
        name: "Atrament",
        dark: graded(0x3a86ff, 0xececec, 0x000000, 0x000000, 0x000000),
        light: graded(0x1f5fd1, 0x111111, 0xffffff, 0xffffff, 0xffffff),
        strong: false,
        glass: Some((0.86, 0.9)),
    },
    BuiltIn {
        id: "kontrast",
        name: "Wysoki kontrast",
        dark: graded(0x1a73e8, 0xffffff, 0x000000, 0x000000, 0x0a0a0a),
        light: graded(0x0050c8, 0x000000, 0xffffff, 0xffffff, 0xffffff),
        strong: true,
        glass: Some((0.92, 0.95)),
    },
];

fn seeds_of(t: &Tones, light: bool) -> Seeds {
    Seeds {
        light,
        accent: rgb(t.accent),
        text: rgb(t.text),
        dock: rgb(t.dock),
        dock_top: t.dock_top.map(rgb),
        surface: rgb(t.surface),
    }
}

/// `a` and `b` mixed, `t` of the way to `b` (opaque).
fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: 1.0,
    }
}

/// WCAG relative luminance.
pub fn luminance(c: Color) -> f32 {
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio, 1–21.
pub fn contrast(a: Color, b: Color) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// White or black, whichever stands out more from `bg`: where text on it is pushed to read.
fn away_from(bg: Color) -> Color {
    if contrast(Color::WHITE, bg) >= contrast(Color::BLACK, bg) {
        Color::WHITE
    } else {
        Color::BLACK
    }
}

/// The lowest contrast `fg` has against any of `backgrounds`.
fn least_contrast(fg: Color, backgrounds: &[Color]) -> f32 {
    backgrounds
        .iter()
        .map(|b| contrast(fg, *b))
        .fold(f32::INFINITY, f32::min)
}

/// `fg`, or the nearest step from it towards white or black (whichever stands out more from the
/// first background) that reaches `min` against every background.
fn readable(fg: Color, backgrounds: &[Color], min: f32) -> Color {
    let enough = |c: Color| least_contrast(c, backgrounds) >= min;
    if enough(fg) {
        return fg;
    }
    let target = away_from(backgrounds[0]);
    (1..=20)
        .map(|i| mix(fg, target, i as f32 / 20.0))
        .find(|c| enough(*c))
        .unwrap_or(target)
}

/// A whole palette from a theme's few colours: secondary text mixed from the text towards the
/// surface (and kept readable on it), washes and outlines in white or black with a touch of the
/// accent, the settings window a shade off the surface, solid cards, tracks, fields and wells
/// from the surface. The text itself is lifted to 4.5:1 against the surface at least, so a
/// careless choice never leaves the settings window unreadable.
pub fn derive(id: &'static str, name: String, s: &Seeds, strong: bool, glass: Option<(f32, f32)>) -> Palette {
    let base = if s.light { light_palette() } else { default_palette() };
    let light = s.light;
    let ink = base.ink;
    let (white, black) = (Color::WHITE, Color::BLACK);
    let accent = s.accent.with_alpha(1.0);
    let surface = s.surface.with_alpha(1.0);
    let dock = s.dock.with_alpha(1.0);
    let settings = mix(surface, black, if light { 0.045 } else { 0.25 });
    let windows = [surface, settings];
    let text = readable(s.text.with_alpha(1.0), &windows, 4.5);
    let (m, f) = match (strong, light) {
        (true, _) => (0.2, 0.35),
        (false, true) => (0.28, 0.45),
        (false, false) => (0.35, 0.55),
    };
    let muted = readable(mix(text, surface, m), &windows, 4.5);
    let faint = readable(mix(text, surface, f), &windows, 3.0);
    let top = s.dock_top.map(|c| c.with_alpha(1.0)).unwrap_or_else(|| {
        if light {
            mix(dock, white, 0.6)
        } else {
            mix(dock, white, 0.065)
        }
    });
    // Washes and outlines: the mode's white or black, a quarter of the way to the accent.
    let tint = mix(ink, accent, 0.25);
    let rim = match (strong, light) {
        (true, true) => black.with_alpha(0.45),
        (true, false) => white.with_alpha(0.5),
        (false, true) => mix(black, accent, 0.3).with_alpha(0.12),
        (false, false) => mix(white, accent, 0.35).with_alpha(0.15),
    };
    let card_solid = if light {
        mix(surface, white, 0.7)
    } else {
        mix(surface, black, 0.2)
    };
    Palette {
        id,
        name,
        text,
        muted,
        faint,
        accent,
        dock: vec![top, dock],
        rim,
        sheen: base.sheen,
        popup: surface.with_alpha(if strong { 1.0 } else { 0.97 }),
        card: tint.with_alpha(if light { 0.04 } else { 0.035 }),
        card_hover: tint.with_alpha(0.09),
        card_stroke: tint.with_alpha(if strong { 0.35 } else { 0.07 }),
        hover: tint.with_alpha(if light { 0.08 } else { 0.13 }),
        settings,
        light,
        ink,
        card_solid,
        card_solid_hover: mix(card_solid, ink, 0.05),
        track: if light {
            mix(surface, black, 0.13)
        } else {
            mix(surface, white, 0.08)
        },
        field: if light {
            mix(surface, white, 0.8)
        } else {
            mix(surface, black, 0.25)
        },
        well: if light {
            mix(surface, black, 0.08)
        } else {
            mix(surface, black, 0.65)
        },
        glass: glass.unwrap_or(base.glass),
    }
}

fn built_in(b: &BuiltIn, light: bool) -> Palette {
    let tones = if light { &b.light } else { &b.dark };
    derive(b.id, b.name.into(), &seeds_of(tones, light), b.strong, b.glass)
}

/// Windows' colours while its high-contrast mode is on (Settings > Accessibility > Contrast
/// themes): the window, its text, the highlight and the grey of disabled text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemContrast {
    pub window: Color,
    pub text: Color,
    pub highlight: Color,
    pub gray: Color,
}

/// The "Wysoki kontrast" theme in Windows' high-contrast colours, drawn solid (`glass` 1): its
/// text and secondary text in the window text, as Windows draws them, faint text in the grey,
/// outlines in the text and the accent in the highlight. The dock puts white on its accent, so
/// a light highlight (Aquatic's cyan, Night sky's lilac) is darkened until white on it keeps 3:1,
/// still standing out 3:1 from the window; the theme's own accent if no shade of it does.
pub fn system_contrast_palette(c: &SystemContrast) -> Palette {
    let b = BUILT_IN.iter().find(|b| b.id == "kontrast").unwrap_or(&BUILT_IN[0]);
    let window = c.window.with_alpha(1.0);
    let text = c.text.with_alpha(1.0);
    let light = luminance(window) > luminance(text);
    let accent = (0..=20)
        .map(|i| mix(c.highlight, Color::BLACK, i as f32 / 20.0))
        .find(|a| contrast(Color::WHITE, *a) >= 3.0 && contrast(*a, window) >= 3.0)
        .unwrap_or_else(|| rgb(if light { b.light.accent } else { b.dark.accent }));
    let seeds = Seeds {
        light,
        accent,
        text,
        dock: window,
        dock_top: Some(window),
        surface: window,
    };
    let mut p = derive(b.id, b.name.into(), &seeds, true, Some((1.0, 1.0)));
    p.muted = p.text;
    p.faint = readable(c.gray.with_alpha(1.0), &[window], 3.0);
    p.rim = p.text;
    p.settings = window;
    p
}

/// The status colours on a dark surface: green for good, amber for a warning, red for errors,
/// alerts and destructive actions. `inks` lightens them where a theme needs it.
const GOOD: u32 = 0x30d158;
const WARN: u32 = 0xff9f0a;
const BAD: u32 = 0xff453a;
/// The same on a light surface: Windows' own light-theme colours (Fluent's success, caution and
/// critical). `inks` darkens them where a theme needs it.
const GOOD_LIGHT: u32 = 0x0f7b0f;
const WARN_LIGHT: u32 = 0x9d5d00;
const BAD_LIGHT: u32 = 0xc42b1c;

/// The colours text and status are drawn in: `var(--text)`, `--muted`, `--faint`, `--good`,
/// `--warn` and `--bad`, each made readable where the theme puts it (`inks`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inks {
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
}

/// `c` drawn at its own alpha over `under` (taken as opaque).
fn over(c: Color, under: Color) -> Color {
    mix(under, c.with_alpha(1.0), c.a)
}

/// The theme's inks for a bar drawn as `bar` (its colours top to bottom, each at the alpha it is
/// drawn with, empty without a surface of its own: `theme::dock_layers`) and menus drawn in
/// `menu` (`theme::menu_color`: the bar's flat fill, or the popup colour without a bar surface).
/// The opaque popup colour (`var(--surface)`: lists, fields, the system flyout) counts too.
///
/// The glass of the bar and the menus lets the wallpaper through, and the wallpaper can be
/// anything. So text, secondary text and faint text read (4.5, 4.5 and 3:1) on them over a
/// black and over a white wallpaper, as far as any colour can: dark glass over a white wallpaper
/// can leave no colour enough contrast, and then they go as far as white (or black) does.
/// Secondary text is never brighter than the text, nor faint text than secondary text.
///
/// The status colours keep their hue and read (4.5:1) on the bar's and the menus' own colours.
/// On light themes they are Windows' light-theme colours, also read through the glass over a
/// white wallpaper and darkened only where a theme needs it; a black wallpaper under light glass
/// is left out, as it would turn them nearly black. On dark themes they lighten at most 70 % of
/// the way to white (a white wallpaper under dark glass is left out, as it would turn them
/// white), and white on the red keeps 3:1, as badges and buttons put white on it.
pub fn inks(p: &Palette, bar: &[Color], menu: Color) -> Inks {
    let surface = p.popup.with_alpha(1.0);
    // Text drawn with an alpha of its own (a pack's faint text) as it shows on the popup colour.
    let solid = |c: Color| over(c, surface);
    let layers: Vec<Color> = bar.iter().copied().chain([menu]).collect();
    let mut opaque = vec![surface];
    opaque.extend(layers.iter().map(|c| c.with_alpha(1.0)));
    let mut all = opaque.clone();
    all.extend(
        layers
            .iter()
            .flat_map(|c| [over(*c, Color::BLACK), over(*c, Color::WHITE)]),
    );
    let stands_out = |c: Color| contrast(c, surface);
    let text = readable(solid(p.text), &all, 4.5);
    let muted = readable(solid(p.muted), &all, 4.5);
    let muted = if stands_out(muted) > stands_out(text) {
        text
    } else {
        muted
    };
    let faint = readable(solid(p.faint), &all, 3.0);
    let faint = if stands_out(faint) > stands_out(muted) {
        muted
    } else {
        faint
    };

    let (good, warn, bad) = if away_from(surface) == Color::BLACK {
        let mut on = opaque.clone();
        on.extend(layers.iter().map(|c| over(*c, Color::WHITE)));
        let ink = |hue: u32| readable(rgb(hue), &on, 4.5);
        (ink(GOOD_LIGHT), ink(WARN_LIGHT), ink(BAD_LIGHT))
    } else {
        let status = |hue: u32, keep: &dyn Fn(Color) -> bool| {
            let steps: Vec<Color> = (0..=14)
                .map(|i| mix(rgb(hue), Color::WHITE, i as f32 / 20.0))
                .filter(|c| keep(*c))
                .collect();
            steps
                .iter()
                .find(|c| least_contrast(**c, &opaque) >= 4.5)
                .or_else(|| {
                    steps
                        .iter()
                        .max_by(|a, b| least_contrast(**a, &opaque).total_cmp(&least_contrast(**b, &opaque)))
                })
                .copied()
                .unwrap_or(rgb(hue))
        };
        (
            status(GOOD, &|_| true),
            status(WARN, &|_| true),
            status(BAD, &|c| contrast(Color::WHITE, c) >= 3.0),
        )
    };
    Inks {
        text,
        muted,
        faint,
        good,
        warn,
        bad,
    }
}

/// `#rrggbb` (or `#rgb`, with or without the `#`).
pub fn parse_hex(text: &str) -> Option<Color> {
    let hex = text.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok().map(rgb),
        3 => {
            let full: String = hex.chars().flat_map(|d| [d, d]).collect();
            u32::from_str_radix(&full, 16).ok().map(rgb)
        }
        _ => None,
    }
}

/// A colour as `#rrggbb` (alpha left out).
pub fn hex(c: Color) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

/// The custom theme's colours from the settings; one that does not read is the default's.
pub fn custom_seeds(c: &crate::config::CustomTheme) -> Seeds {
    let fallback = crate::config::CustomTheme::default();
    let pick = |v: &str, d: &str| parse_hex(v).or_else(|| parse_hex(d)).unwrap_or_default();
    Seeds {
        light: c.light,
        accent: pick(&c.accent, &fallback.accent),
        text: pick(&c.text, &fallback.text),
        dock: pick(&c.dock, &fallback.dock),
        dock_top: None,
        surface: pick(&c.surface, &fallback.surface),
    }
}

/// The user's own theme, from `config.custom_theme`.
pub fn custom_palette() -> Palette {
    let seeds = crate::config::get(|c| custom_seeds(&c.custom_theme));
    derive(CUSTOM, "Własny".into(), &seeds, false, None)
}

/// The colours a theme was made from, to start the custom theme from it: a built-in theme's own,
/// or read off any other palette (its accent, text, the bottom of its glass, its popups).
pub fn seeds_from(p: &Palette) -> Seeds {
    if let Some(b) = BUILT_IN.iter().find(|b| b.id == p.id) {
        return seeds_of(if p.light { &b.light } else { &b.dark }, p.light);
    }
    Seeds {
        light: p.light,
        accent: p.accent.with_alpha(1.0),
        text: p.text.with_alpha(1.0),
        dock: p.dock.last().copied().unwrap_or_default().with_alpha(1.0),
        dock_top: None,
        surface: p.popup.with_alpha(1.0),
    }
}

/// `#AARRGGBB` (XAML's order) or `#RRGGBB`.
fn argb(text: &str) -> Option<Color> {
    let hex = text.trim().strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        8 => Some(rgba(n & 0xff_ffff, (n >> 24) as f32 / 255.0)),
        6 => Some(rgb(n)),
        _ => None,
    }
}

/// A token's colours: one for a brush, its stops for a gradient.
fn stops(value: &Value) -> Vec<Color> {
    match value {
        Value::String(s) => argb(s).into_iter().collect(),
        Value::Object(o) => o
            .get("stops")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().and_then(argb)).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// JSON with `//` and `/* */` comments and trailing commas (the packs' JSONC), as plain JSON.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for n in chars.by_ref() {
                    if last == '*' && n == '/' {
                        break;
                    }
                    last = n;
                }
            }
            _ => out.push(c),
        }
    }
    // Trailing commas before a closing bracket.
    let mut cleaned = String::with_capacity(out.len());
    let bytes: Vec<char> = out.chars().collect();
    for (i, &c) in bytes.iter().enumerate() {
        if c == ',' {
            let next = bytes[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(c);
    }
    cleaned
}

/// A pack's palette: its tokens over the default, the mode's own (`dark` or `light`) last.
fn pack_palette(id: &'static str, theme_json: &str, pack_json: &str, light: bool) -> Option<Palette> {
    let theme: Value = serde_json::from_str(&strip_jsonc(theme_json)).ok()?;
    let pack: Value = serde_json::from_str(&strip_jsonc(pack_json)).ok()?;
    let mut tokens = serde_json::Map::new();
    for part in ["tokens", if light { "light" } else { "dark" }] {
        if let Some(Value::Object(o)) = pack.get(part) {
            tokens.extend(o.clone());
        }
    }
    let first = |key: &str| tokens.get(key).and_then(|v| stops(v).first().copied());
    let mut p = if light { light_palette() } else { default_palette() };
    p.id = id;
    p.name = theme.get("name").and_then(Value::as_str).unwrap_or(id).to_string();
    if let Some(c) = first("TextPrimary") {
        p.text = c;
    }
    if let Some(c) = first("TextSecondary") {
        p.muted = c;
        p.faint = c.with_alpha(c.a * 0.7);
    }
    if let Some(c) = first("AccentBrush").or_else(|| first("WidgetAccent")) {
        p.accent = c;
    }
    if let Some(v) = tokens.get("DockMaterial") {
        let s: Vec<Color> = stops(v).into_iter().map(|c| c.with_alpha(1.0)).collect();
        if !s.is_empty() {
            p.dock = s;
        }
    }
    // The rim's top colour, at the weight the default rim has against its own top stop.
    if let Some(c) = first("DockBorderMaterial") {
        p.rim = c.with_alpha((c.a * 0.45).min(0.3));
    }
    if let Some(v) = tokens.get("DockHighlight") {
        let mut s = stops(v);
        if !s.is_empty() {
            let clear = s[s.len() - 1].with_alpha(0.0);
            s.push(clear);
            p.sheen = s;
        }
    }
    if let Some(c) = first("SurfacePopup") {
        p.popup = c;
    }
    if let Some(c) = first("WidgetIsland").or_else(|| first("WidgetCard")) {
        p.card = c;
    }
    if let Some(c) = first("WidgetCardHover") {
        p.card_hover = c;
    }
    if let Some(c) = first("WidgetIslandStroke").or_else(|| first("WidgetCardStroke")) {
        p.card_stroke = c;
    }
    if let Some(c) = first("SurfaceHover") {
        p.hover = c;
    }
    if let Some(c) = first("SettingsBackground") {
        p.settings = c.with_alpha(1.0);
    }
    Some(p)
}

thread_local! {
    static LIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Windows' high-contrast colours while that mode is on (`set_system_contrast`).
    static SYSTEM_CONTRAST: std::cell::Cell<Option<SystemContrast>> = const { std::cell::Cell::new(None) };
    /// The inks last set as colour variables; None before the first `apply`.
    static INKS: std::cell::Cell<Option<Inks>> = const { std::cell::Cell::new(None) };
}

/// Windows' high-contrast mode turned on (with its colours) or off; `apply` then follows it.
pub fn set_system_contrast(colors: Option<SystemContrast>) {
    SYSTEM_CONTRAST.with(|s| s.set(colors));
}

/// Whether Windows' high-contrast mode is on: the bar and menus are then drawn solid.
pub fn system_contrast() -> bool {
    SYSTEM_CONTRAST.with(std::cell::Cell::get).is_some()
}

/// Whether themes are in their light variant now.
pub fn is_light() -> bool {
    LIGHT.with(std::cell::Cell::get)
}

/// Every theme in the current mode: the default, the built-in ones, the bundled packs, the
/// custom one ("Własny", in its own mode), then the user's folders.
pub fn all() -> Vec<Palette> {
    let light = is_light();
    let mut out = vec![if light { light_palette() } else { default_palette() }];
    out.extend(BUILT_IN.iter().map(|b| built_in(b, light)));
    out.extend(PACKS.iter().filter_map(|(id, t, p)| pack_palette(id, t, p, light)));
    out.push(custom_palette());
    out.extend(user_themes().into_iter().map(|u| u.palette));
    out
}

/// Whether `id` is one of the user's themes.
pub fn is_user(id: &str) -> bool {
    id.starts_with("user:")
}

/// The theme in use.
pub fn active() -> Palette {
    ACTIVE.with(|a| a.borrow().clone())
}

/// Switches to the theme `id` (the default for an unknown one), light or dark, and repaints.
/// While Windows' high-contrast mode is on, its colours win (`system_contrast_palette`).
pub fn apply(id: &str, light: bool) {
    if LIGHT.with(|l| l.replace(light)) != light {
        // The user's themes are read for one mode.
        USER.with(|u| *u.borrow_mut() = None);
    }
    let system = SYSTEM_CONTRAST.with(std::cell::Cell::get);
    let palette = match &system {
        Some(c) => system_contrast_palette(c),
        None => all()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| if light { light_palette() } else { default_palette() }),
    };
    let icons = if system.is_some() {
        None
    } else {
        user_themes()
            .into_iter()
            .find(|u| u.palette.id == id)
            .and_then(|u| u.icons)
    };
    let icons_changed = ACTIVE_ICONS.with(|a| *a.borrow() != icons);
    if icons_changed {
        ACTIVE_ICONS.with(|a| *a.borrow_mut() = icons);
        crate::services::icons::clear_cache();
    }
    // The bar's material and opacity decide how much wallpaper shows through behind the text.
    let opacity = crate::config::get(|c| c.opacity);
    let inks = inks(
        &palette,
        &crate::theme::dock_layers(&palette, opacity),
        crate::theme::menu_color(&palette),
    );
    if ACTIVE.with(|a| *a.borrow() == palette) && !icons_changed && INKS.with(std::cell::Cell::get) == Some(inks) {
        return;
    }
    set_var("text", inks.text);
    set_var("muted", inks.muted);
    set_var("faint", inks.faint);
    set_var("good", inks.good);
    set_var("warn", inks.warn);
    set_var("bad", inks.bad);
    INKS.with(|i| i.set(Some(inks)));
    set_var("accent", palette.accent);
    set_var("ink", palette.ink);
    set_var("surface", palette.popup.with_alpha(1.0));
    set_var("field", palette.field);
    set_var("card", palette.card_solid);
    set_var("card-hover", palette.card_solid_hover);
    set_var("track", palette.track);
    set_var("well", palette.well);
    // A slider's thumb: opaque, white on light themes as in Windows.
    set_var(
        "knob",
        if palette.light {
            Color::rgba8(0xff, 0xff, 0xff, 1.0)
        } else {
            Color::rgba8(0x45, 0x45, 0x49, 1.0)
        },
    );
    ACTIVE.with(|a| *a.borrow_mut() = palette);
    crate::ui::window::invalidate_all();
}

/// A colour as CSS (`rgba(r,g,b,a)`), for gradients built from a palette.
pub fn css(c: Color) -> String {
    format!(
        "rgba({},{},{},{:.3})",
        (c.r * 255.0).round() as u8,
        (c.g * 255.0).round() as u8,
        (c.b * 255.0).round() as u8,
        c.a
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_pack_reads() {
        let all: Vec<Palette> = all().into_iter().filter(|p| !is_user(p.id)).collect();
        assert_eq!(all.len(), 20, "{:?}", all.iter().map(|p| p.id).collect::<Vec<_>>());
        let cat = all.iter().find(|p| p.id == "catppuccin").unwrap();
        assert_eq!(cat.name, "Catppuccin Mocha");
        assert_eq!(cat.text, rgb(0xcdd6f4));
        assert_eq!(cat.dock.len(), 3);
        assert!(all.iter().all(|p| !p.dock.is_empty() && p.popup.a > 0.5));
    }

    /// Every built-in theme, dark and light, keeps its text readable on its bar, menus, cards and
    /// settings window, and its accent carries white text and reads as text on those surfaces.
    #[test]
    fn built_in_themes_are_readable() {
        let mut ids = std::collections::HashSet::new();
        for b in &BUILT_IN {
            assert!(ids.insert(b.id), "{} twice", b.id);
            for light in [false, true] {
                let p = built_in(b, light);
                let who = format!("{} ({})", b.id, if light { "light" } else { "dark" });
                let surface = p.popup.with_alpha(1.0);
                let dock = *p.dock.last().unwrap();
                assert_eq!(p.light, light, "{who}");
                // The surfaces text sits on.
                for (what, bg) in [
                    ("menu", surface),
                    ("settings", p.settings),
                    ("dock", dock),
                    ("dock top", p.dock[0]),
                    ("card", p.card_solid),
                ] {
                    assert!(
                        contrast(p.text, bg) >= 7.0,
                        "{who}: text on {what} {:.2}",
                        contrast(p.text, bg)
                    );
                    assert!(
                        contrast(p.muted, bg) >= 4.5,
                        "{who}: muted on {what} {:.2}",
                        contrast(p.muted, bg)
                    );
                    assert!(
                        contrast(p.faint, bg) >= 3.0,
                        "{who}: faint on {what} {:.2}",
                        contrast(p.faint, bg)
                    );
                    assert!(
                        contrast(p.accent, bg) >= 3.0,
                        "{who}: accent on {what} {:.2}",
                        contrast(p.accent, bg)
                    );
                }
                assert!(
                    contrast(p.accent, Color::WHITE) >= 3.0,
                    "{who}: white on accent {:.2}",
                    contrast(p.accent, Color::WHITE)
                );
                // Light themes are light, dark ones dark.
                assert_eq!(luminance(surface) > 0.4, light, "{who}: surface");
                assert_inks_read(&p, &who);
            }
        }
    }

    /// The bar as `theme::dock_layers` draws `p` at full opacity, with the menus' colour
    /// (`theme::menu_color`: the bar's flat fill): flat glass (the bottom colour at the glass's
    /// mean alpha), opentaskbar's gradient, solid.
    fn bars(p: &Palette) -> [(&'static str, Vec<Color>, Color); 3] {
        let (top, bottom) = p.glass;
        let last = *p.dock.last().unwrap();
        let n = (p.dock.len() - 1).max(1) as f32;
        let gradient = p
            .dock
            .iter()
            .enumerate()
            .map(|(i, c)| c.with_alpha(top + (bottom - top) * i as f32 / n))
            .collect();
        let flat = last.with_alpha((top + bottom) / 2.0);
        [
            ("flat glass", vec![flat], flat),
            ("gradient", gradient, flat),
            ("solid", vec![last], last),
        ]
    }

    /// The inks (`inks`) read on the theme's menus and bar, and through the bar's glass over a
    /// black and a white wallpaper.
    fn assert_inks_read(p: &Palette, who: &str) {
        let surface = p.popup.with_alpha(1.0);
        let light = away_from(surface) == Color::BLACK;
        for (what, bar, menu) in bars(p) {
            let k = inks(p, &bar, menu);
            let who = format!("{who}, {what}");
            // The popup colour, the bar and the menus, and both over a black and a white wallpaper.
            let layers: Vec<Color> = bar.iter().copied().chain([menu]).collect();
            let mut opaque = vec![surface];
            opaque.extend(layers.iter().map(|c| c.with_alpha(1.0)));
            let mut all = opaque.clone();
            all.extend(
                layers
                    .iter()
                    .flat_map(|c| [over(*c, Color::BLACK), over(*c, Color::WHITE)]),
            );
            // Secondary text never stands out more than the text, nor faint text than secondary.
            assert!(
                contrast(k.muted, surface) <= contrast(k.text, surface),
                "{who}: muted over text"
            );
            assert!(
                contrast(k.faint, surface) <= contrast(k.muted, surface),
                "{who}: faint over muted"
            );
            // Dark glass at 63 % over a white wallpaper leaves even white under 4.5:1: there the
            // text goes as far as it can (checked above), and only flat glass and solid are held
            // to the full contrast.
            if what != "gradient" || light {
                for (name, c, min) in [("text", k.text, 4.5), ("muted", k.muted, 4.5), ("faint", k.faint, 3.0)] {
                    let least = least_contrast(c, &all);
                    assert!(least >= min, "{who}: {name} through the glass {least:.2}");
                }
            }
            // Status colours: on the menus' and the bar's own colours, and under a light bar also
            // through the glass over a white wallpaper; white on the red keeps 3:1.
            let mut status_on = opaque.clone();
            if light {
                status_on.extend(layers.iter().map(|c| over(*c, Color::WHITE)));
                // Windows' light-theme colours, as they are wherever they already read.
                for (name, c, windows) in [
                    ("good", k.good, GOOD_LIGHT),
                    ("warn", k.warn, WARN_LIGHT),
                    ("bad", k.bad, BAD_LIGHT),
                ] {
                    if least_contrast(rgb(windows), &status_on) >= 4.5 {
                        assert_eq!(c, rgb(windows), "{who}: {name} is Windows' own");
                    }
                }
            }
            let status_on = status_on.as_slice();
            for (name, c) in [("good", k.good), ("warn", k.warn)] {
                let least = least_contrast(c, status_on);
                assert!(least >= 4.5, "{who}: {name} {least:.2}");
            }
            let white = contrast(Color::WHITE, k.bad);
            assert!(white >= 3.0, "{who}: white on bad {white:.2}");
            // The red reaches 4.5:1, or goes as far as white on it allows (a little lighter and
            // white would fall under 3:1).
            let least = least_contrast(k.bad, status_on);
            assert!(
                least >= 4.5 || (least >= 4.0 && contrast(Color::WHITE, mix(k.bad, Color::WHITE, 0.1)) < 3.0),
                "{who}: bad {least:.2}"
            );
        }
    }

    /// Windows' contrast themes (Aquatic, Desert, Dusk, Night sky) give a solid bar in their own
    /// colours, every ink readable on it.
    #[test]
    fn system_contrast_themes_read() {
        for (name, window, text, highlight, gray) in [
            ("aquatic", 0x202020, 0xffffff, 0x8ee3f0, 0xa6a6a6),
            ("desert", 0xfffaef, 0x3d3d3d, 0x903909, 0x676767),
            ("dusk", 0x2d3236, 0xb6f6f0, 0xa1bfde, 0xa6a6a6),
            ("night sky", 0x000000, 0xffffff, 0xd6b4fd, 0xa6a6a6),
        ] {
            let c = SystemContrast {
                window: rgb(window),
                text: rgb(text),
                highlight: rgb(highlight),
                gray: rgb(gray),
            };
            let p = system_contrast_palette(&c);
            assert_eq!(p.id, "kontrast", "{name}");
            assert_eq!(p.glass, (1.0, 1.0), "{name}");
            assert_eq!(p.muted, p.text, "{name}: secondary text in the window text");
            // The highlight, darkened only as far as white on it needs.
            assert!(contrast(Color::WHITE, p.accent) >= 3.0, "{name}: white on accent");
            assert!(contrast(p.accent, rgb(window)) >= 3.0, "{name}: accent on window");
            if contrast(Color::WHITE, rgb(highlight)) >= 3.0 {
                assert_eq!(p.accent, rgb(highlight), "{name}");
            }
            assert_eq!(p.popup.with_alpha(1.0), rgb(window), "{name}");
            let solid = p.dock.last().unwrap().with_alpha(1.0);
            let k = inks(&p, &[solid], solid);
            for (ink, c, min) in [
                ("text", k.text, 7.0),
                ("muted", k.muted, 7.0),
                ("faint", k.faint, 3.0),
                ("good", k.good, 4.5),
                ("warn", k.warn, 4.5),
            ] {
                assert!(
                    contrast(c, rgb(window)) >= min,
                    "{name}: {ink} {:.2}",
                    contrast(c, rgb(window))
                );
            }
            // The red: as every theme's (`assert_inks_read`).
            assert_inks_read(&p, name);
        }
    }

    #[test]
    fn derive_lifts_unreadable_text_and_reads_custom_colours() {
        let seeds = Seeds {
            light: false,
            accent: rgb(0x0a84ff),
            text: rgb(0x303030),
            dock: rgb(0x202020),
            dock_top: None,
            surface: rgb(0x282828),
        };
        let p = derive(CUSTOM, "Własny".into(), &seeds, false, None);
        assert!(contrast(p.text, rgb(0x282828)) >= 4.5);
        assert!(contrast(p.muted, rgb(0x282828)) >= 4.5);
        // A readable text stays as chosen.
        let fine = Seeds {
            text: rgb(0xeeeeee),
            ..seeds
        };
        assert_eq!(derive(CUSTOM, String::new(), &fine, false, None).text, rgb(0xeeeeee));
        let custom = crate::config::CustomTheme {
            accent: "nope".into(),
            text: "#abc".into(),
            ..Default::default()
        };
        let s = custom_seeds(&custom);
        assert_eq!(s.accent, rgb(0x0a84ff));
        assert_eq!(s.text, rgb(0xaabbcc));
        assert_eq!(hex(s.text), "#aabbcc");
        assert_eq!(parse_hex("12ab3F"), Some(rgb(0x12ab3f)));
        assert_eq!(parse_hex("#12ab3"), None);
    }

    #[test]
    fn jsonc_and_argb() {
        assert_eq!(
            strip_jsonc("{\n // x\n \"a\": \"//\", /* y */ \"b\": [1,],\n}"),
            "{\n \n \"a\": \"//\",  \"b\": [1]\n}"
        );
        assert_eq!(argb("#80FF0000"), Some(rgba(0xff0000, 128.0 / 255.0)));
        assert_eq!(argb("#00FF00"), Some(rgb(0x00ff00)));
        assert_eq!(css(rgba(0x112233, 0.5)), "rgba(17,34,51,0.500)");
    }
}
