//! Port of `src/theme.ts`: visual tokens for the dock. Spacing runs on a 2 px grid: the dock pads
//! its 52 px tiles by 6, widgets sit 6 apart, app icons sit in 44 px slots (12 px between 32 px
//! icons). Values follow lumabar's dark dock: near-black, graphite tiles.
//!
//! The original's `ui` object with getters becomes the `ui` module with functions; constants stay
//! constants. Colours stay CSS strings, as the original passes them around.

use crate::config::{self, DockMode, Material};
use crate::native::shell_icon::system_scale;
use crate::services::taskbar_prefs;
use crate::theme_packs::Palette;
use crate::ui::color::Color;
use crate::util::{js_parse_float, js_round};

pub const BAR_HEIGHT_MIN: f64 = 40.0;
pub const BAR_HEIGHT_MAX: f64 = 80.0;

/// The size preset or `config.barHeight` (0, the default: the height of the Windows taskbar),
/// scaled. Off the bottom edge the hidden taskbar keeps its strip reserved (Windows auto-hides it
/// only at the bottom) and a dock on that edge covers the strip, so there the bar is the
/// taskbar's own thickness, less the strip margins.
fn bar_height() -> f64 {
    let (floating_reserve, bottom_margin) =
        config::get(|c| (c.mode == DockMode::Floating && c.reserves_space(), c.bottom_margin));
    let taskbar = taskbar_prefs::with(|p| p.height);
    if taskbar_prefs::dock_covers_taskbar_strip() {
        let margins = if floating_reserve { 2.0 * bottom_margin } else { 0.0 };
        return 32f64.max(BAR_HEIGHT_MAX.min(((taskbar - margins) / 2.0).floor() * 2.0));
    }
    // The size preset (or `barHeight`) and the scale.
    taskbar_prefs::dock_bar_height(taskbar)
}

/// A logical length that lands on whole device pixels (even ones with `even`). Icons drawn at a
/// fractional size or position are resampled by the renderer and come out blurred; on scaled
/// screens (125 %, 150 %) most logical lengths do, so icon sizes and their offsets snap to this.
pub fn device_px(logical: f64, even: bool) -> f64 {
    let scale = system_scale();
    let px = if even {
        js_round(logical * scale / 2.0) * 2.0
    } else {
        js_round(logical * scale)
    };
    px / scale
}

/// A side-edge column's padding across it, in logical px: its compact tiles get the room.
pub const COMPACT_PAD: f64 = 3.0;

pub mod ui {
    use super::*;

    pub mod dock {
        use super::*;

        /// A deep well (the theme's): opaque, as a translucent fill gets a darker 1 px fringe where
        /// the renderer antialiases its edge.
        pub const BACKGROUND: &str = "var(--well)";
        pub const PADDING: f64 = 6.0;

        /// 18 by default: tile radius + padding, so the corners run parallel.
        pub fn radius() -> f64 {
            config::get(|c| c.corner_radius).clamp(0.0, 32.0)
        }

        pub fn gap() -> f64 {
            config::get(|c| c.widget_gap).clamp(0.0, 16.0)
        }

        /// The user's bar height (config.barHeight).
        pub fn height() -> f64 {
            bar_height()
        }
    }

    pub mod tile {
        use super::*;

        fn material() -> Material {
            config::get(|c| c.widget_material)
        }

        /// A widget's tile: nothing on the bar (opentaskbar's look), the theme's glass island, or a card.
        pub fn background() -> String {
            match material() {
                Material::None => "rgba(0,0,0,0)".to_string(),
                Material::Glass => crate::theme_packs::css(crate::theme_packs::active().card),
                Material::Solid => BACKGROUND.to_string(),
            }
        }

        pub fn hover() -> String {
            let p = crate::theme_packs::active();
            match material() {
                Material::None => crate::theme_packs::css(p.hover),
                Material::Glass => crate::theme_packs::css(p.card_hover),
                Material::Solid => HOVER.to_string(),
            }
        }

        /// The tile's 1 px outline, None without one.
        pub fn border() -> Option<String> {
            match material() {
                Material::None => None,
                Material::Glass => Some(crate::theme_packs::css(crate::theme_packs::active().card_stroke)),
                Material::Solid => Some(BORDER.to_string()),
            }
        }

        /// Tiles without a surface of their own are set apart by thin lines, as joined ones are.
        pub fn separated() -> bool {
            material() == Material::None
        }

        pub const BACKGROUND: &str = "var(--card)";
        pub const HOVER: &str = "var(--card-hover)";
        /// Hover on a joined tile (transparent on the shared card): the taskbar button's white wash.
        pub const HOVER_JOINED: &str = "rgba(var(--ink),0.06)";
        /// Side padding of a tile's content; `ROUND` where it starts with a round icon or ring.
        pub const INSET_SIDE: f64 = 10.0;
        pub const INSET_ROUND: f64 = 8.0;
        pub const BORDER: &str = "rgba(var(--ink),0.05)";
        pub const RADIUS: f64 = 12.0;

        /// Square controls inside a tile (album art, media buttons): the tile minus 5 px above and
        /// below, at most 30, on even device pixels so they centre on whole pixels.
        pub fn control() -> f64 {
            device_px(30f64.min(height() - 10.0), true)
        }

        /// Two lines of text in a tile (clock, media, language).
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Lines {
            pub primary: f64,
            pub secondary: f64,
            pub gap: f64,
            pub line_height: f64,
        }

        /// Sized so both lines fit with room to spare: the 48 px Windows-height bar gets the
        /// taskbar clock's 12 px lines.
        pub fn lines() -> Lines {
            if height() < 44.0 {
                Lines {
                    primary: 12.0,
                    secondary: 11.0,
                    gap: 0.0,
                    line_height: 1.2,
                }
            } else {
                Lines {
                    primary: 13.0,
                    secondary: 12.0,
                    gap: 2.0,
                    line_height: 1.25,
                }
            }
        }

        /// The bar minus its padding, on even device pixels so a centred icon sits on whole pixels.
        pub fn height() -> f64 {
            device_px(bar_height() - 12.0, true)
        }
    }

    /// One slot per app icon (and the Start button): the icon sits centred, the indicator below it.
    pub mod app {
        use super::*;

        /// 32 px in the default 64 px bar, scaled with the bar, on even pixels.
        pub fn icon() -> f64 {
            let scale = (config::get(|c| c.icon_scale) / 100.0).clamp(0.7, 1.3);
            // Half the bar, as Windows draws 24 px icons on its 48 px taskbar.
            let bar = bar_height();
            let base = bar / 2.0;
            // Never taller than the tile minus room for the running indicator.
            device_px(16f64.max((bar - 22.0).min(base * scale)), true)
        }

        pub fn slot() -> f64 {
            device_px(icon() + 12.0, true)
        }

        /// The square behind an app (in front, asking for attention, hovered), 4 px narrower than
        /// the slot, as Windows 11 draws its 40 px plate in a 44 px button.
        pub fn plate() -> f64 {
            (slot() - device_px(4.0, true)).min(tile::height())
        }
    }

    // The theme's text and accent colours (crate::theme_packs): opentaskbar's cool slate grey by
    // default, which reads on glass and on the wallpaper.
    pub const TEXT: &str = "var(--text)";
    pub const MUTED: &str = "var(--muted)";
    pub const FAINT: &str = "var(--faint)";
    // Status colours: the theme makes each one readable on the bar and the menus, light or dark
    // (`theme_packs::inks`).
    /// Good, done, up.
    pub const GREEN: &str = "var(--good)";
    /// Errors, alerts, destructive actions, down. White on it keeps 3:1.
    pub const DANGER: &str = "var(--bad)";
    /// The same red as `DANGER`: one red for one meaning.
    pub const RED: &str = DANGER;
    /// The theme's accent (Windows' blue in the default theme).
    pub const BLUE: &str = "var(--accent)";
    /// A warning, between `GREEN` and `DANGER`.
    pub const ORANGE: &str = "var(--warn)";
    pub const TRACK: &str = "var(--track)";
}

/// The bar's material: the user's, solid while Windows' high-contrast mode is on.
fn dock_material() -> Material {
    if crate::theme_packs::system_contrast() {
        Material::Solid
    } else {
        config::get(|c| c.dock_material)
    }
}

/// The bar's opacity: the user's `opacity`, full while Windows' high-contrast mode is on.
fn dock_opacity(opacity: f64) -> f64 {
    if crate::theme_packs::system_contrast() {
        1.0
    } else {
        opacity
    }
}

/// The bar's flat fill in `palette`'s colours: its dock colour at the glass's mean alpha (Glass)
/// or opaque (Solid), times the user's `opacity`; None when the bar has no surface.
fn bar_fill(palette: &Palette, material: Material, opacity: f64) -> Option<Color> {
    let a = opacity.clamp(0.2, 1.0) as f32;
    let dock = palette.dock.last().copied().unwrap_or_default();
    let (top, bottom) = palette.glass;
    match material {
        Material::Glass => Some(dock.with_alpha((top + bottom) / 2.0 * a)),
        Material::Solid => Some(dock.with_alpha(a)),
        Material::None => None,
    }
}

/// The bar's colours as `palette` draws them at `opacity` (the user's), top to bottom, each at its
/// alpha: the glass's gradient, or one flat fill (`bar_fill`), or nothing without a surface.
pub fn dock_layers(palette: &Palette, opacity: f64) -> Vec<Color> {
    let (material, opacity) = (dock_material(), dock_opacity(opacity));
    let stops = &palette.dock;
    match material {
        // opentaskbar's glass: the theme's colours from 63% at the top to 69% at the bottom
        // (the default theme's #2B313E over #1B2029).
        Material::Glass if config::get(|c| c.dock_gradient) && stops.len() >= 2 => {
            let a = opacity.clamp(0.2, 1.0) as f32;
            let (top, bottom) = palette.glass;
            let n = (stops.len() - 1) as f32;
            stops
                .iter()
                .enumerate()
                .map(|(i, c)| c.with_alpha((top + (bottom - top) * i as f32 / n) * a))
                .collect()
        }
        // Flat glass (the default, or a theme with one dock colour) and the solid fill: the
        // theme's dock colour, glass at the gradient's mean alpha.
        _ => bar_fill(palette, material, opacity).into_iter().collect(),
    }
}

/// The bar background at the user's opacity (the theme's #0c0c0e).
pub fn dock_background(opacity: f64) -> String {
    let layers = dock_layers(&crate::theme_packs::active(), opacity);
    let css = crate::theme_packs::css;
    match layers.as_slice() {
        [] => "rgba(0,0,0,0)".to_string(),
        [one] => css(*one),
        many => {
            let n = (many.len() - 1) as f32;
            let parts: Vec<String> = many
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{} {}%", css(*c), (i as f32 / n * 100.0).round()))
                .collect();
            format!("linear-gradient(to bottom, {})", parts.join(", "))
        }
    }
}

/// Sets the interface font from the settings now and whenever they change.
pub fn follow_font() {
    fn apply() {
        crate::ui::text::set_ui_font(match config::get(|c| c.ui_font) {
            config::UiFont::Inter => "Inter",
            config::UiFont::Segoe => "Segoe UI",
        });
    }
    apply();
    std::mem::forget(config::on_config_changed(apply));
}

/// The bar's 1 px rim: a light edge on glass, a faint one on a solid fill, none without a surface.
pub fn dock_rim() -> Option<String> {
    let rim = crate::theme_packs::active().rim;
    if crate::theme_packs::system_contrast() {
        // Windows' high-contrast mode outlines the bar in its text colour.
        return Some(crate::theme_packs::css(rim));
    }
    match dock_material() {
        Material::Glass => Some(crate::theme_packs::css(rim)),
        Material::Solid => Some(crate::theme_packs::css(rim.with_alpha(rim.a * 0.5))),
        Material::None => None,
    }
}

/// The glass sheen: light along the top edge, gone by the middle of the bar. Only with the
/// gradient on (`dock_gradient`): flat glass has none.
pub fn dock_sheen() -> Option<String> {
    if dock_material() != Material::Glass || !config::get(|c| c.dock_gradient) {
        return None;
    }
    let stops = crate::theme_packs::active().sheen;
    // Spread over the top 45% of the bar, as opentaskbar's DockHighlight (0, 8, 22, 45%).
    const AT: [u32; 4] = [0, 8, 22, 45];
    let n = stops.len();
    let parts: Vec<String> = stops
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let at = if n == 4 {
                AT[i]
            } else {
                (45 * i / (n.max(2) - 1)) as u32
            };
            format!("{} {at}%", crate::theme_packs::css(*c))
        })
        .collect();
    let clear = crate::theme_packs::css(stops.last().copied().unwrap_or_default().with_alpha(0.0));
    Some(format!(
        "linear-gradient(to bottom, {}, {clear} 100%)",
        parts.join(", ")
    ))
}

/// The menus' colour in `palette`: the bar's flat fill when the bar has a surface (flat even
/// with the gradient on), else the theme's popup surface (#252B37 at 97%); opaque when
/// `menu_material` is Solid, and while Windows' high-contrast mode is on (the bar is solid then).
pub fn menu_color(palette: &Palette) -> Color {
    let (menu, opacity) = config::get(|c| (c.menu_material, c.opacity));
    let fill = bar_fill(palette, dock_material(), dock_opacity(opacity)).unwrap_or(palette.popup);
    match menu {
        Material::Solid => fill.with_alpha(1.0),
        _ => fill,
    }
}

/// Menus, previews, tips and flyouts: the bar's colour (see `menu_color`).
pub fn menu_background() -> String {
    crate::theme_packs::css(menu_color(&crate::theme_packs::active()))
}

/// The menus' colour, opaque: small menus over a menu (in the Start menu, in the to-do list).
pub fn menu_solid_background() -> String {
    crate::theme_packs::css(menu_color(&crate::theme_packs::active()).with_alpha(1.0))
}

/// The settings window's surface over its acrylic backdrop (the theme's, at 74%).
pub fn settings_background() -> String {
    crate::theme_packs::css(crate::theme_packs::active().settings.with_alpha(0.74))
}

/// WM_SETTINGCHANGE's action when Windows' high-contrast mode is turned on or off, or its colours
/// change (SPI_SETHIGHCONTRAST).
const SPI_SETHIGHCONTRAST: u32 = 0x0043;

/// Windows' high-contrast colours while that mode is on (Settings > Accessibility > Contrast
/// themes), None while it is off.
fn read_system_contrast() -> Option<crate::theme_packs::SystemContrast> {
    use windows::Win32::Graphics::Gdi::{
        COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
    };
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut HIGHCONTRASTW as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    if !hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    // A COLORREF is 0x00BBGGRR.
    let sys = |index: SYS_COLOR_INDEX| {
        let v = unsafe { GetSysColor(index) };
        Color::rgba8(v as u8, (v >> 8) as u8, (v >> 16) as u8, 1.0)
    };
    Some(crate::theme_packs::SystemContrast {
        window: sys(COLOR_WINDOW),
        text: sys(COLOR_WINDOWTEXT),
        highlight: sys(COLOR_HIGHLIGHT),
        gray: sys(COLOR_GRAYTEXT),
    })
}

/// Sets the interface font and the colour theme from the settings now and whenever they change.
/// While Windows' high-contrast mode is on, the bar takes its colours instead, drawn solid.
pub fn follow_look() {
    fn apply() {
        crate::theme_packs::set_system_contrast(read_system_contrast());
        let light = match config::get(|c| c.theme_mode) {
            config::ThemeMode::Dark => false,
            config::ThemeMode::Light => true,
            // The taskbar's mode: Windows' "default Windows mode".
            config::ThemeMode::System => crate::native::actions::read_theme().1,
        };
        crate::theme_packs::apply(&config::get(|c| c.theme.clone()), light);
    }
    apply();
    std::mem::forget(config::on_config_changed(apply));
    // Windows switched between light and dark (Settings > Personalization > Colors), or turned
    // its high-contrast mode on or off.
    std::mem::forget(crate::native::shell_events::on_shell_event(|e| {
        if let crate::native::shell_events::ShellEvent::Setting { action, area } = e
            && (area == "ImmersiveColorSet" || *action == SPI_SETHIGHCONTRAST)
        {
            apply();
        }
    }));
    follow_font();
}

/// The popup's rim.
pub const MENU_RIM: &str = "rgba(var(--ink),0.09)";

/// Channels of `#rrggbb` or `rgb()`/`rgba()`, alpha when given; None for anything else.
fn channels(color: &str) -> Option<Vec<f64>> {
    let lower = color.to_ascii_lowercase();
    if lower.contains("var(") {
        let c = crate::ui::color::Color::parse(&lower)?;
        return Some(vec![
            (c.r * 255.0) as f64,
            (c.g * 255.0) as f64,
            (c.b * 255.0) as f64,
            c.a as f64,
        ]);
    }
    if let Some(hex) = lower.strip_prefix('#')
        && hex.len() == 6
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(
            (0..3)
                .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0) as f64)
                .collect(),
        );
    }
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    if inner.contains(')') {
        return None;
    }
    Some(inner.split(',').map(js_parse_float).collect())
}

/// A channel as the original prints it (`${n}`).
fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn css(r: f64, g: f64, b: f64, a: Option<f64>) -> String {
    match a {
        None => format!("rgb({},{},{})", num(r), num(g), num(b)),
        Some(a) => format!("rgba({},{},{},{})", num(r), num(g), num(b), num(a)),
    }
}

/// `color` (rgb()/rgba()/#rrggbb) with its channels scaled by 1 - amount: 0.15 is 15% darker.
pub fn darken(color: &str, amount: f64) -> String {
    let Some(parts) = channels(color) else {
        return color.to_string();
    };
    let k = 1.0 - amount;
    let c = |v: f64| js_round(v * k);
    let at = |i: usize| parts.get(i).copied().unwrap_or(f64::NAN);
    css(c(at(0)), c(at(1)), c(at(2)), parts.get(3).copied())
}

/// The hover fill of a tile with its own colour: a little lighter on a dark colour, a little
/// darker on a light one, as the taskbar washes its buttons (white over dark, black over light).
pub fn hover_shade(color: &str) -> String {
    // #rgb is #rrggbb with each digit doubled.
    let full = match color.strip_prefix('#') {
        Some(short) if short.len() == 3 && short.bytes().all(|b| b.is_ascii_hexdigit()) => {
            format!("#{}", short.chars().flat_map(|d| [d, d]).collect::<String>())
        }
        _ => color.to_string(),
    };
    let parts = if full.starts_with('#') {
        channels(&full)
    } else {
        channels(color)
    };
    let Some(parts) = parts else {
        return color.to_string();
    };
    let at = |i: usize| parts.get(i).copied().unwrap_or(f64::NAN);
    let (r, g, b) = (at(0), at(1), at(2));
    let light = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0 > 0.6;
    let mix = |v: f64| js_round(if light { v * 0.92 } else { v + (255.0 - v) * 0.07 });
    css(mix(r), mix(g), mix(b), parts.get(3).map(|a| (a + 0.06).min(1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darken_matches_the_original() {
        assert_eq!(darken("#646464", 0.15), "rgb(85,85,85)");
        assert_eq!(darken("rgba(100, 200, 50, 0.5)", 0.1), "rgba(90,180,45,0.5)");
        assert_eq!(darken("red", 0.15), "red");
    }

    #[test]
    fn hover_shade_matches_the_original() {
        assert_eq!(hover_shade("#000"), "rgb(18,18,18)");
        assert_eq!(hover_shade("#ffffff"), "rgb(235,235,235)");
        assert_eq!(hover_shade("rgba(0,0,0,0.5)"), "rgba(18,18,18,0.56)");
    }

    #[test]
    fn background_at_opacity() {
        config::update(|c| c.dock_material = Material::Solid);
        assert_eq!(dock_background(1.0), "rgba(27,32,41,1.000)");
        assert_eq!(dock_background(0.5), "rgba(27,32,41,0.500)");
        assert_eq!(dock_background(0.1), "rgba(27,32,41,0.200)");
        config::update(|c| {
            c.dock_material = Material::Glass;
            c.dock_gradient = true;
        });
        assert!(dock_background(1.0).starts_with("linear-gradient(to bottom, rgba(43,49,62,0.630) 0%"));
        assert!(dock_sheen().is_some());
    }

    #[test]
    fn flat_glass_without_gradient() {
        config::update(|c| {
            c.dock_material = Material::Glass;
            c.dock_gradient = false;
        });
        // The theme's dock colour (#1B2029, as `Solid`) at the mean of 63% and 69%, and no sheen.
        assert_eq!(dock_background(1.0), "rgba(27,32,41,0.660)");
        assert_eq!(dock_background(0.5), "rgba(27,32,41,0.330)");
        assert!(dock_sheen().is_none());
        assert!(dock_rim().is_some());
    }

    #[test]
    fn menus_take_the_bars_colour() {
        config::update(|c| {
            c.dock_material = Material::Glass;
            c.dock_gradient = true;
            c.menu_material = Material::Glass;
            c.opacity = 1.0;
        });
        // The bar's flat glass, even with its gradient on.
        assert_eq!(menu_background(), "rgba(27,32,41,0.660)");
        config::update(|c| c.opacity = 0.5);
        assert_eq!(menu_background(), "rgba(27,32,41,0.330)");
        // "Pełne" menus: the bar's colour, opaque.
        config::update(|c| c.menu_material = Material::Solid);
        assert_eq!(menu_background(), "rgba(27,32,41,1.000)");
        config::update(|c| {
            c.dock_material = Material::Solid;
            c.menu_material = Material::Glass;
        });
        assert_eq!(menu_background(), "rgba(27,32,41,0.500)");
        assert_eq!(menu_solid_background(), "rgba(27,32,41,1.000)");
        // A bar without a surface: the theme's popup colour (#252B37 at 97%).
        config::update(|c| c.dock_material = Material::None);
        assert_eq!(menu_background(), "rgba(37,43,55,0.970)");
        assert_eq!(menu_solid_background(), "rgba(37,43,55,1.000)");
    }
}
