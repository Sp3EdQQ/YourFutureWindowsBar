//! CSS colours as Tarve's renderer reads them: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`,
//! `rgba()` (comma or space separated, `/ alpha`), `transparent` and the basic names.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::util::js_parse_float;

/// Straight (not premultiplied) RGBA, each 0–1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    pub const WHITE: Color = Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const BLACK: Color = Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    pub fn rgba8(r: u8, g: u8, b: u8, a: f32) -> Color {
        Color {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    pub fn with_alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }

    /// This colour with its alpha multiplied by `k` (opacity).
    pub fn fade(self, k: f32) -> Color {
        Color { a: self.a * k, ..self }
    }

    pub fn is_visible(self) -> bool {
        self.a > 0.0
    }

    /// Mix in straight alpha, as CSS transitions interpolate premultiplied: a fade to transparent
    /// keeps the colour instead of darkening.
    pub fn lerp(a: Color, b: Color, t: f32) -> Color {
        let pa = [a.r * a.a, a.g * a.a, a.b * a.a];
        let pb = [b.r * b.a, b.g * b.a, b.b * b.a];
        let alpha = a.a + (b.a - a.a) * t;
        if alpha <= 0.0 {
            return Color::TRANSPARENT;
        }
        let mix = |i: usize| (pa[i] + (pb[i] - pa[i]) * t) / alpha;
        Color {
            r: mix(0),
            g: mix(1),
            b: mix(2),
            a: alpha,
        }
    }

    pub fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a.clamp(0.0, 1.0),
        }
    }

    pub fn parse(text: &str) -> Option<Color> {
        let s = text.trim().to_ascii_lowercase();
        if let Some(name) = s.strip_prefix("var(--").and_then(|r| r.strip_suffix(')')) {
            return var(name.trim());
        }
        // `rgba(var(--ink),0.06)`: a theme colour's channels with an alpha of its own.
        if s.contains("var(--") && (s.starts_with("rgba(") || s.starts_with("rgb(")) {
            let mut out = String::with_capacity(s.len());
            let mut rest = s.as_str();
            while let Some(at) = rest.find("var(--") {
                out.push_str(&rest[..at]);
                let after = &rest[at + 6..];
                let end = after.find(')')?;
                let c = var(after[..end].trim())?;
                out.push_str(&format!(
                    "{},{},{}",
                    (c.r * 255.0).round(),
                    (c.g * 255.0).round(),
                    (c.b * 255.0).round()
                ));
                rest = &after[end + 1..];
            }
            out.push_str(rest);
            return Color::parse(&out);
        }
        if let Some(hex) = s.strip_prefix('#') {
            return parse_hex(hex);
        }
        let named = match s.as_str() {
            "transparent" => Some(Color::TRANSPARENT),
            "white" => Some(Color::WHITE),
            "black" => Some(Color::BLACK),
            "red" => Some(Color::rgba8(255, 0, 0, 1.0)),
            "green" => Some(Color::rgba8(0, 128, 0, 1.0)),
            "blue" => Some(Color::rgba8(0, 0, 255, 1.0)),
            "gray" | "grey" => Some(Color::rgba8(128, 128, 128, 1.0)),
            "orange" => Some(Color::rgba8(255, 165, 0, 1.0)),
            "yellow" => Some(Color::rgba8(255, 255, 0, 1.0)),
            _ => None,
        };
        if named.is_some() {
            return named;
        }
        let inner = s
            .strip_prefix("rgba(")
            .or_else(|| s.strip_prefix("rgb("))?
            .strip_suffix(')')?;
        let parts: Vec<&str> = inner.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
        if parts.len() < 3 {
            return None;
        }
        let channel = |p: &str| {
            let v = js_parse_float(p);
            let v = if p.ends_with('%') { v * 2.55 } else { v };
            (v.clamp(0.0, 255.0) / 255.0) as f32
        };
        let alpha = parts.get(3).map_or(1.0, |p| {
            let v = js_parse_float(p);
            (if p.ends_with('%') { v / 100.0 } else { v }).clamp(0.0, 1.0) as f32
        });
        Some(Color {
            r: channel(parts[0]),
            g: channel(parts[1]),
            b: channel(parts[2]),
            a: alpha,
        })
    }
}

fn parse_hex(hex: &str) -> Option<Color> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|d| d * 17);
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 => Some(Color::rgba8(digit(0)?, digit(1)?, digit(2)?, 1.0)),
        4 => Some(Color::rgba8(digit(0)?, digit(1)?, digit(2)?, digit(3)? as f32 / 255.0)),
        6 => Some(Color::rgba8(pair(0)?, pair(2)?, pair(4)?, 1.0)),
        8 => Some(Color::rgba8(pair(0)?, pair(2)?, pair(4)?, pair(6)? as f32 / 255.0)),
        _ => None,
    }
}

thread_local! {
    /// Theme colours by name, for `var(--name)` (set by the theme in use).
    static VARS: std::cell::RefCell<std::collections::HashMap<String, Color>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Sets the colour `var(--name)` stands for.
pub fn set_var(name: &str, color: Color) {
    VARS.with(|v| v.borrow_mut().insert(name.to_string(), color));
}

/// The colour of `var(--name)`: the theme's, else the default dark palette's.
fn var(name: &str) -> Option<Color> {
    if let Some(c) = VARS.with(|v| v.borrow().get(name).copied()) {
        return Some(c);
    }
    let hex: u32 = match name {
        "text" => 0xf3f4f6,
        "muted" => 0xaab2c0,
        "faint" => 0x7c8698,
        "accent" => 0x0a84ff,
        "ink" => 0xffffff,
        "surface" => 0x252b37,
        "field" => 0x1c1c1c,
        "card" => 0x1c1c1f,
        "card-hover" => 0x252529,
        "track" => 0x2c2c30,
        "well" => 0x0c0c0e,
        "knob" => 0x454549,
        _ => return None,
    };
    Some(Color::rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0))
}

/// Anything a style setter takes as a colour.
pub trait IntoColor {
    fn into_color(self) -> Option<Color>;
}

impl IntoColor for Color {
    fn into_color(self) -> Option<Color> {
        Some(self)
    }
}

impl IntoColor for &str {
    fn into_color(self) -> Option<Color> {
        let c = Color::parse(self);
        if c.is_none() {
            elog!("[ui] bad colour {self:?}");
        }
        c
    }
}

impl IntoColor for String {
    fn into_color(self) -> Option<Color> {
        self.as_str().into_color()
    }
}

impl IntoColor for &String {
    fn into_color(self) -> Option<Color> {
        self.as_str().into_color()
    }
}

impl IntoColor for Option<Color> {
    fn into_color(self) -> Option<Color> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_css_colours() {
        assert_eq!(Color::parse("#fff"), Some(Color::WHITE));
        assert_eq!(Color::parse("#0c0c0e"), Some(Color::rgba8(12, 12, 14, 1.0)));
        assert_eq!(
            Color::parse("rgba(var(--ink),0.06)"),
            Some(Color::rgba8(255, 255, 255, 0.06))
        );
        assert_eq!(Color::parse("rgb(1 2 3 / 50%)"), Some(Color::rgba8(1, 2, 3, 0.5)));
        assert_eq!(Color::parse("#00000080").map(|c| (c.a * 255.0).round()), Some(128.0));
        assert_eq!(Color::parse("transparent"), Some(Color::TRANSPARENT));
        assert_eq!(Color::parse("nope"), None);
    }

    #[test]
    fn fading_to_transparent_keeps_the_hue() {
        let red = Color::rgba8(255, 0, 0, 1.0);
        let mid = Color::lerp(red, Color::TRANSPARENT, 0.5);
        assert_eq!((mid.r, mid.a), (1.0, 0.5));
    }
}
