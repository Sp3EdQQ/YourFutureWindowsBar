//! The gallery's "Motywy" page, as opentaskbar's Themes page: a card per colour theme with a
//! small dock drawn in its colours; a click on a card switches to that theme. Below the cards the
//! user builds their own theme ("Własny"): a kind (dark or light) and four colours, each with
//! hue, saturation and lightness sliders, a hex field and a few presets; the rest of the palette
//! is derived (`theme_packs::derive`). Every change switches to the custom theme, so the dock and
//! this window show it live.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::config::{self, CustomTheme};
use crate::gallery::settings::choice;
use crate::theme::ui;
use crate::theme_packs::{CUSTOM, Palette, Seeds, all, contrast, css, custom_palette, custom_seeds, hex, luminance};
use crate::theme_packs::{is_user, parse_hex, reload_user_themes, seeds_from, user_dir};
use crate::ui::color::Color;
use crate::ui::controls::{InputOptions, input_with, select, set_input_value};
use crate::ui::lucide::icon;
use crate::ui::{Align, Cursor, El, Justify, Sides, StateStyle, column, label, pct, pressable, row, view};

const CARD_W: f32 = 220.0;
const PREVIEW_H: f32 = 84.0;

/// The bar's glass as CSS, top to bottom, at `alpha`; flat in the theme's dock colour with the
/// gradient off (`dock_gradient`), as `theme::dock_background` draws it.
fn glass(p: &Palette, alpha: f32) -> String {
    if !config::get(|c| c.dock_gradient) {
        return css(p.dock.last().copied().unwrap_or_default().with_alpha(alpha));
    }
    let n = p.dock.len().max(2) - 1;
    let stops: Vec<String> = p
        .dock
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let t = i as f32 / n as f32;
            format!("{} {}%", css(c.with_alpha(alpha)), (t * 100.0).round())
        })
        .collect();
    if stops.len() > 1 {
        format!("linear-gradient(to bottom, {})", stops.join(", "))
    } else {
        css(p.dock[0])
    }
}

/// A small dock in the theme's colours: its glass and rim, the accent's tile and three icons,
/// a divider and two lines of text.
fn mini_dock(p: &Palette) -> El {
    let glass = glass(p, 0.9);
    let tile = |c: String| view().s(move |s| s.w(14).h(14).radius(4).bg(c.as_str()).shrink(0));
    let line = |w: f32, c: String| view().s(move |s| s.w(w).h(3).radius(2).bg(c.as_str()));
    row()
        .s(|s| {
            s.h(30)
                .padding((0.0, 9.0))
                .gap(6)
                .radius(10)
                .align(Align::Center)
                .bg_css(&glass)
                .border_width(1)
                .border_color(css(p.rim.with_alpha(p.rim.a.max(0.12))))
        })
        .child(tile(css(p.accent)))
        .child(tile(css(p.muted.with_alpha(0.55))))
        .child(tile(css(p.muted.with_alpha(0.4))))
        .child(tile(css(p.muted.with_alpha(0.4))))
        .child(view().s(|s| s.w(1).h(14).bg(css(p.muted.with_alpha(0.35)))))
        .child(
            column()
                .s(|s| s.gap(3))
                .child(line(22.0, css(p.text.with_alpha(0.85))))
                .child(line(14.0, css(p.muted.with_alpha(0.6)))),
        )
}

fn backdrop(p: &Palette) -> String {
    format!(
        "linear-gradient(135deg, {}, {})",
        css(p.settings.with_alpha(1.0)),
        css(p.dock.last().copied().unwrap_or_default())
    )
}

/// A card's picture: the small dock on the theme's own backdrop.
fn preview(p: &Palette) -> El {
    let backdrop = backdrop(p);
    view()
        .s(move |s| {
            s.h(PREVIEW_H)
                .align(Align::Center)
                .justify(Justify::Center)
                .bg_css(&backdrop)
        })
        .child(mini_dock(p))
}

/// The tick on the chosen card, white on the accent.
fn tick(accent: &str) -> El {
    let accent = accent.to_string();
    view()
        .s(move |s| {
            s.w(20)
                .h(20)
                .radius(10)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .bg(accent.as_str())
        })
        .child(icon("check", 12.0, "#ffffff", 3.0))
}

fn card(p: Palette, selected: bool) -> El {
    let id = p.id.to_string();
    let accent = css(p.accent);
    let footer = row()
        .s(|s| s.h(44).padding((0.0, 12.0)).gap(8).align(Align::Center))
        .child(label(p.name.clone(), 13, ui::TEXT).s(|s| s.weight(600).flex(1).min_w(0).nowrap().ellipsis()))
        .child(if selected {
            tick(&accent)
        } else {
            row()
                .s(|s| s.gap(4).align(Align::Center))
                .child(view().s(|s| {
                    s.w(9)
                        .h(9)
                        .radius(5)
                        .border_width(1)
                        .border_color(css(p.muted.with_alpha(0.6)))
                        .bg(css(p.dock[p.dock.len() - 1]))
                }))
                .child(view().s(|s| s.w(9).h(9).radius(5).bg(accent.as_str())))
        });
    pressable()
        .key(format!("theme-{id}"))
        .on_click(move || {
            config::update(|c| c.theme = id.clone());
            config::save_config();
        })
        .s(move |s| {
            s.w(CARD_W)
                .radius(10)
                .clip()
                .cursor(Cursor::Pointer)
                .bg("rgba(var(--ink),0.04)")
                .border_width(if selected { 2 } else { 1 })
                .border_color(if selected {
                    accent.clone()
                } else {
                    "rgba(var(--ink),0.08)".to_string()
                })
                .hover(StateStyle::new().bg("rgba(var(--ink),0.07)"))
        })
        .child(preview(&p))
        .child(footer)
}

fn button(text: &str, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.h(30)
                .padding((0.0, 12.0))
                .radius(6)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg("rgba(var(--ink),0.07)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.08)")
                .hover(StateStyle::new().bg("rgba(var(--ink),0.11)"))
        })
        .child(label(text.to_string(), 12, ui::TEXT).s(|s| s.weight(600).nowrap()))
}

fn heading(text: &str) -> El {
    label(text.to_string(), 13, ui::MUTED).s(|s| s.weight(700).margin(crate::ui::Sides::all(0.0).top(8.0)))
}

// ---------------------------------------------------------------- the custom theme

/// One of the custom theme's colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Accent,
    Text,
    Dock,
    Surface,
}

impl Token {
    const ALL: [Token; 4] = [Token::Accent, Token::Text, Token::Dock, Token::Surface];

    fn key(self) -> &'static str {
        match self {
            Token::Accent => "accent",
            Token::Text => "text",
            Token::Dock => "dock",
            Token::Surface => "surface",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Token::Accent => "Akcent",
            Token::Text => "Tekst",
            Token::Dock => "Pasek",
            Token::Surface => "Okna",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Token::Accent => "Zaznaczenia, przełączniki, suwaki i przyciski. Napisy na nim są białe.",
            Token::Text => "Napisy na pasku, w menu i w tym oknie; jaśniejsze odcienie dobierają się same.",
            Token::Dock => "Szkło paska (jego krycie ustawisz na stronie Pasek zadań).",
            Token::Surface => {
                "Okno ustawień, karty widżetów, pola i listy. Menu i podglądy mają kolor paska; ten dostają tylko przy materiale paska „Brak”."
            }
        }
    }

    fn get(self, c: &CustomTheme) -> &str {
        match self {
            Token::Accent => &c.accent,
            Token::Text => &c.text,
            Token::Dock => &c.dock,
            Token::Surface => &c.surface,
        }
    }

    fn set(self, c: &mut CustomTheme, v: String) {
        match self {
            Token::Accent => c.accent = v,
            Token::Text => c.text = v,
            Token::Dock => c.dock = v,
            Token::Surface => c.surface = v,
        }
    }

    fn seed(self, s: &Seeds) -> Color {
        match self {
            Token::Accent => s.accent,
            Token::Text => s.text,
            Token::Dock => s.dock,
            Token::Surface => s.surface,
        }
    }

    /// Quick picks: accents a white label reads on; light and dark texts; glass and surfaces in
    /// the custom theme's kind.
    fn presets(self, light: bool) -> &'static [u32] {
        match (self, light) {
            (Token::Accent, false) => &[
                0x0a84ff, 0x4f93d0, 0x1e9aa5, 0x3f9e62, 0x8a63d2, 0xc76ba8, 0xd63ad6, 0xdb5247, 0xd9622b, 0xc2702a,
            ],
            (Token::Accent, true) => &[
                0x0369a1, 0x2f6ea8, 0x137784, 0x2b7a48, 0x6b45b5, 0xa64d8c, 0xa020a0, 0xb3322a, 0xb84a12, 0xa0561b,
            ],
            (Token::Text, false) => &[
                0xffffff, 0xf3f4f6, 0xf2f2f2, 0xe6edf5, 0xe3efe6, 0xf1e6d6, 0xefe9fb, 0xf6e9e7,
            ],
            (Token::Text, true) => &[
                0x000000, 0x1b1b1b, 0x1d1d1f, 0x1c2430, 0x17261c, 0x3a2c1e, 0x241b36, 0x2e1b19,
            ],
            (Token::Dock, false) => &[
                0x000000, 0x1b2029, 0x232325, 0x1f2631, 0x18241d, 0x201b2c, 0x0d2126, 0x241a1a,
            ],
            (Token::Dock, true) => &[
                0xffffff, 0xf3f3f3, 0xececec, 0xe6ebf2, 0xe2ede5, 0xebe5f6, 0xede2cf, 0xf4e6e3,
            ],
            (Token::Surface, false) => &[
                0x000000, 0x252b37, 0x2c2c2e, 0x2a3240, 0x233229, 0x2d263d, 0x15303a, 0x332b23,
            ],
            (Token::Surface, true) => &[
                0xffffff, 0xfafafa, 0xf7f9fc, 0xf6faf7, 0xfaf8fe, 0xf5fbfc, 0xfaf3e7, 0xfdf7f6,
            ],
        }
    }
}

thread_local! {
    /// The colour whose sliders are open, and its hue, saturation and lightness (kept here, so a
    /// grey keeps the hue it had while its saturation is dragged back up).
    static OPEN: Cell<Option<(Token, [f32; 3])>> = const { Cell::new(None) };
    /// The theme "Zacznij od" last copied.
    static BASE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Opens the sliders of a custom colour ("accent", "text", "dock", "surface"), for the offscreen
/// capture (`--gallery-capture out.png themes#accent`).
pub fn open_picker(key: &str) {
    if let Some(t) = Token::ALL.into_iter().find(|t| t.key() == key) {
        let colour = t.seed(&config::get(|c| custom_seeds(&c.custom_theme)));
        OPEN.with(|o| o.set(Some((t, to_hsl(colour)))));
    }
}

fn input_id(t: Token) -> String {
    format!("custom-theme-{}", t.key())
}

/// Changes the custom theme, switches to it (the whole UI is the preview) and saves.
fn edit(f: impl FnOnce(&mut CustomTheme)) {
    config::update(|c| {
        f(&mut c.custom_theme);
        c.theme = CUSTOM.to_string();
    });
    config::save_config();
}

/// Sets one colour from the sliders or a preset, and its hex field with it.
fn set_colour(t: Token, c: Color) {
    let value = hex(c);
    set_input_value(&input_id(t), &value);
    edit(|ct| t.set(ct, value));
}

/// Hue, saturation and lightness, each 0–1.
fn to_hsl(c: Color) -> [f32; 3] {
    let (r, g, b) = (c.r, c.g, c.b);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-6 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s.min(1.0), l]
}

fn from_hsl([h, s, l]: [f32; 3]) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h6 = (h.rem_euclid(1.0)) * 6.0;
    let x = c * (1.0 - (h6.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match h6 as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    Color {
        r: (r + m).clamp(0.0, 1.0),
        g: (g + m).clamp(0.0, 1.0),
        b: (b + m).clamp(0.0, 1.0),
        a: 1.0,
    }
}

/// A slider over a colour track (hue, saturation or lightness): `value` 0–1.
fn tone_slider(value: f32, track: String, on_change: impl Fn(f32) + 'static) -> El {
    const THUMB: f32 = 16.0;
    let on_change = Rc::new(on_change);
    let at = pct(value.clamp(0.0, 1.0) * 100.0);
    view()
        .on_drag(move |e| {
            let travel = (e.width - THUMB).max(1.0);
            on_change(((e.local_x - THUMB / 2.0) / travel).clamp(0.0, 1.0));
        })
        .s(|s| s.relative().flex(1).min_w(0).h(20).cursor(Cursor::Pointer))
        .child(view().s(move |s| {
            s.absolute()
                .left(0)
                .right(0)
                .top(4)
                .h(12)
                .radius(6)
                .bg_css(&track)
                .border_width(1)
                .border_color("rgba(var(--ink),0.14)")
        }))
        .child(
            view()
                .s(|s| s.absolute().left(THUMB / 2.0).right(THUMB / 2.0).top(0).bottom(0))
                .child(view().s(move |s| {
                    s.absolute()
                        .left(at)
                        .top(2)
                        .w(THUMB)
                        .h(THUMB)
                        .margin(Sides::all(0.0).left(-THUMB / 2.0))
                        .radius(THUMB / 2.0)
                        .bg("#ffffff")
                        .border_width(2)
                        .border_color("rgba(0,0,0,0.55)")
                })),
        )
}

/// The open colour's sliders and presets.
fn picker(t: Token, hsl: [f32; 3], light: bool) -> El {
    let [h, s, l] = hsl;
    let pure = |h: f32| css(from_hsl([h, 1.0, 0.5]));
    let hues = format!(
        "linear-gradient(to right, {})",
        (0..=6).map(|i| pure(i as f32 / 6.0)).collect::<Vec<_>>().join(", ")
    );
    let sats = format!(
        "linear-gradient(to right, {}, {})",
        css(from_hsl([h, 0.0, l])),
        css(from_hsl([h, 1.0, l]))
    );
    let lights = format!(
        "linear-gradient(to right, #000000, {}, #ffffff)",
        css(from_hsl([h, s, 0.5]))
    );
    let line = |name: &str, value: String, slider: El| {
        row()
            .s(|s| s.gap(12).align(Align::Center))
            .child(label(name.to_string(), 12, ui::MUTED).s(|s| s.w(84).shrink(0)))
            .child(slider)
            .child(label(value, 12, ui::MUTED).s(|s| s.w(40).shrink(0).tabular()))
    };
    let moved = move |hsl: [f32; 3]| {
        OPEN.with(|o| o.set(Some((t, hsl))));
        set_colour(t, from_hsl(hsl));
    };
    let presets =
        row()
            .s(|s| s.gap(6).wrap(true).align(Align::Center))
            .children(t.presets(light).iter().enumerate().map(|(i, &c)| {
                let colour = Color::rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, 1.0);
                pressable()
                    .key(format!("preset-{i}"))
                    .on_click(move || {
                        OPEN.with(|o| o.set(Some((t, to_hsl(colour)))));
                        set_colour(t, colour);
                    })
                    .s(move |s| {
                        s.w(22)
                            .h(22)
                            .radius(6)
                            .cursor(Cursor::Pointer)
                            .bg(css(colour))
                            .border_width(1)
                            .border_color("rgba(var(--ink),0.25)")
                            .hover(StateStyle::new().border_color("rgba(var(--ink),0.7)"))
                    })
            }));
    column()
        .key(format!("picker-{}", t.key()))
        .s(|s| {
            s.gap(10)
                .padding(Sides::from((12.0, 16.0)))
                .bg("rgba(var(--ink),0.03)")
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(line(
            "Odcień",
            format!("{}°", (h * 360.0).round() as i32),
            tone_slider(h, hues, move |v| moved([v, s, l])),
        ))
        .child(line(
            "Nasycenie",
            format!("{}%", (s * 100.0).round() as i32),
            tone_slider(s, sats, move |v| moved([h, v, l])),
        ))
        .child(line(
            "Jasność",
            format!("{}%", (l * 100.0).round() as i32),
            tone_slider(l, lights, move |v| moved([h, s, v])),
        ))
        .child(
            row()
                .s(|s| s.gap(12).align(Align::Center))
                .child(label("Gotowe", 12, ui::MUTED).s(|s| s.w(84).shrink(0)))
                .child(presets),
        )
}

/// A row of the editor: name and explanation on the left, the control on the right.
fn editor_row(name: &str, about: Option<&str>, control: El) -> El {
    row()
        .s(|s| {
            s.align(Align::Center)
                .gap(16)
                .min_h(56)
                .padding(Sides::from((10.0, 16.0)))
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(
            column()
                .s(|s| s.flex(1).gap(2).min_w(0))
                .child(label(name.to_string(), 13, ui::TEXT).s(|s| s.weight(500)))
                .child(about.map(|a| label(a.to_string(), 11, ui::MUTED))),
        )
        .child(control)
}

/// A colour's row: its swatch (a click opens the sliders) and its hex field.
fn colour_row(t: Token, ct: &CustomTheme, seeds: &Seeds) -> El {
    let colour = t.seed(seeds);
    let open = OPEN.with(Cell::get).filter(|(o, _)| *o == t);
    let swatch = pressable()
        .key(format!("swatch-{}", t.key()))
        .on_click(move || {
            let now = OPEN.with(Cell::get);
            OPEN.with(|o| {
                o.set(match now {
                    Some((o, _)) if o == t => None,
                    _ => Some((t, to_hsl(colour))),
                })
            });
            crate::ui::window::invalidate_all();
        })
        .s(move |s| {
            s.w(44)
                .h(30)
                .radius(7)
                .shrink(0)
                .align(Align::End)
                .justify(Justify::Center)
                .padding(Sides::all(0.0).right(4.0))
                .cursor(Cursor::Pointer)
                .bg(css(colour))
                .border_width(if open.is_some() { 2 } else { 1 })
                .border_color(if open.is_some() {
                    "var(--accent)"
                } else {
                    "rgba(var(--ink),0.25)"
                })
                .hover(StateStyle::new().border_color("rgba(var(--ink),0.6)"))
        })
        .child(icon(
            if open.is_some() { "chevron-up" } else { "chevron-down" },
            12.0,
            if luminance(colour) > 0.4 { "#000000" } else { "#ffffff" },
            2.5,
        ));
    let field = input_with(
        &input_id(t),
        t.get(ct),
        "#rrggbb",
        InputOptions {
            max_len: Some(7),
            style: Some(crate::ui::Style::new().w(96)),
            ..InputOptions::default()
        },
        move |v| {
            if let Some(c) = parse_hex(&v)
                && v.trim().trim_start_matches('#').len() == 6
            {
                OPEN.with(|o| {
                    if let Some((open, _)) = o.get()
                        && open == t
                    {
                        o.set(Some((t, to_hsl(c))));
                    }
                });
                edit(|ct| t.set(ct, hex(c)));
            }
        },
    );
    column()
        .key(format!("colour-{}", t.key()))
        .child(editor_row(
            t.name(),
            Some(t.about()),
            row()
                .s(|s| s.gap(8).align(Align::Center).shrink(0))
                .child(swatch)
                .child(field),
        ))
        .child(open.map(|(_, hsl)| picker(t, hsl, ct.light)))
}

/// A ratio as Polish text: "4,5:1".
fn ratio(r: f32) -> String {
    format!("{:.1}:1", r).replace('.', ",")
}

/// What could make the custom theme hard to read.
fn warnings(seeds: &Seeds, p: &Palette) -> Vec<String> {
    let mut out = Vec::new();
    let surface = seeds.surface;
    if p.text != seeds.text {
        out.push(format!(
            "Tekst za słabo odcina się od tła okien ({}; potrzeba co najmniej 4,5:1). Żeby dało się czytać, WindowsBar {} go do {}.",
            ratio(contrast(seeds.text, surface).min(contrast(seeds.text, p.settings))),
            if luminance(p.text) > luminance(seeds.text) {
                "rozjaśnia"
            } else {
                "przyciemnia"
            },
            hex(p.text)
        ));
    }
    let on_dock = contrast(seeds.text, seeds.dock);
    if on_dock < 4.5 {
        out.push(format!("Tekst słabo widać na pasku ({}).", ratio(on_dock)));
    }
    let white = contrast(seeds.accent, Color::WHITE);
    if white < 3.0 {
        out.push(format!(
            "Biały napis na akcencie będzie słabo widoczny ({}). Wybierz ciemniejszy akcent.",
            ratio(white)
        ));
    }
    let accent = contrast(seeds.accent, surface);
    if accent < 3.0 {
        out.push(format!(
            "Akcent ginie na tle okien ({}): suwaki i zaznaczenia będą mało widoczne.",
            ratio(accent)
        ));
    }
    if seeds.light != (luminance(surface) > 0.18) {
        out.push(if seeds.light {
            "Rodzaj „Jasny” przy ciemnym tle okien: linie i podświetlenia będą ledwo widoczne.".to_string()
        } else {
            "Rodzaj „Ciemny” przy jasnym tle okien: linie i podświetlenia będą ledwo widoczne.".to_string()
        });
    }
    out
}

/// The custom theme's preview: its dock on its backdrop, beside a menu drawn in its colours
/// (text, secondary text, a button in the accent with white text, a link in the accent) on the
/// menus' own colour, `theme::menu_color`.
fn custom_preview(p: &Palette) -> El {
    let backdrop = backdrop(p);
    let text = css(p.text);
    let muted = css(p.muted);
    let accent = css(p.accent);
    let menu = column()
        .s(|s| {
            s.w(210)
                .shrink(0)
                .gap(8)
                .padding(12)
                .radius(10)
                .bg(css(crate::theme::menu_color(p)))
                .border_width(1)
                .border_color(css(p.ink.with_alpha(0.1)))
        })
        .child(label("Menu", 13, text.as_str()).s(|s| s.weight(700)))
        .child(label("Tekst pomocniczy w menu", 11, muted.as_str()))
        .child(
            row()
                .s(|s| s.gap(6).align(Align::Center).padding(Sides::from((6.0, 8.0))).radius(6))
                .s({
                    let hover = css(p.card_hover);
                    move |s| s.bg(hover.as_str())
                })
                .child(view().s({
                    let accent = accent.clone();
                    move |s| s.w(8).h(8).radius(4).bg(accent.as_str())
                }))
                .child(label("Podświetlona pozycja", 12, text.as_str())),
        )
        .child(
            row()
                .s(|s| s.gap(10).align(Align::Center))
                .child(
                    view()
                        .s({
                            let accent = accent.clone();
                            move |s| {
                                s.h(26)
                                    .padding((0.0, 12.0))
                                    .radius(6)
                                    .justify(Justify::Center)
                                    .bg(accent.as_str())
                            }
                        })
                        .child(label("Przycisk", 12, "#ffffff").s(|s| s.weight(600))),
                )
                .child(label("Odnośnik", 12, accent.as_str()).s(|s| s.weight(600))),
        );
    row()
        .s(move |s| {
            s.gap(20)
                .padding(18)
                .wrap(true)
                .align(Align::Center)
                .justify(Justify::Center)
                .bg_css(&backdrop)
        })
        .child(mini_dock(p))
        .child(menu)
}

/// Makes the custom theme dark or light: when its surface belongs to the other kind, the text,
/// glass and surface become the new kind's defaults; the accent stays.
fn switch_kind(ct: &mut CustomTheme, light: bool) {
    if ct.light == light {
        return;
    }
    ct.light = light;
    let surface = parse_hex(&ct.surface).unwrap_or_default();
    if (luminance(surface) > 0.18) != light {
        let (text, dock, surface) = if light {
            ("#1b1b1b", "#f3f3f3", "#ffffff")
        } else {
            ("#f3f4f6", "#1b2029", "#252b37")
        };
        ct.text = text.into();
        ct.dock = dock.into();
        ct.surface = surface.into();
    }
}

/// The "Rodzaj" choice: switches the kind, and the hex fields with it.
fn set_kind(light: bool) {
    edit(|ct| switch_kind(ct, light));
    for t in Token::ALL {
        let value = config::get(|c| t.get(&c.custom_theme).to_string());
        set_input_value(&input_id(t), &value);
    }
}

/// Starts the custom theme from another theme's colours.
fn start_from(id: &str, themes: &[Palette]) {
    let Some(p) = themes.iter().find(|p| p.id == id) else {
        return;
    };
    let s = seeds_from(p);
    BASE.with(|b| *b.borrow_mut() = id.to_string());
    OPEN.with(|o| o.set(None));
    edit(|ct| {
        ct.light = s.light;
        ct.accent = hex(s.accent);
        ct.text = hex(s.text);
        ct.dock = hex(s.dock);
        ct.surface = hex(s.surface);
    });
    for t in Token::ALL {
        set_input_value(&input_id(t), &hex(t.seed(&s)));
    }
}

/// The editor: the preview, the kind, the four colours, "Zacznij od", hints and a reset.
fn custom_section(themes: &[Palette], current: &str) -> El {
    let ct = config::get(|c| c.custom_theme.clone());
    let seeds = custom_seeds(&ct);
    let palette = custom_palette();
    let active = current == CUSTOM;
    let mut sources: Vec<(String, String)> = vec![(String::new(), "Wybierz motyw…".to_string())];
    sources.extend(
        themes
            .iter()
            .filter(|p| p.id != CUSTOM)
            .map(|p| (p.id.to_string(), p.name.clone())),
    );
    let list: Rc<Vec<Palette>> = Rc::new(themes.to_vec());
    let base = BASE.with(|b| b.borrow().clone());
    let hints = warnings(&seeds, &palette);
    let status: El = if active {
        row()
            .s(|s| s.gap(6).align(Align::Center).shrink(0))
            .child(tick(&css(palette.accent)))
            .child(label("Włączony", 12, ui::MUTED).s(|s| s.weight(600)))
    } else {
        button("Użyj własnego motywu", || {
            config::update(|c| c.theme = CUSTOM.to_string());
            config::save_config();
        })
    };
    let mut body = column()
        .s(|s| {
            s.radius(12)
                .clip()
                .bg("rgba(var(--ink),0.04)")
                .border_width(if active { 2 } else { 1 })
                .border_color(if active {
                    css(palette.accent)
                } else {
                    "rgba(var(--ink),0.06)".to_string()
                })
        })
        .child(custom_preview(&palette))
        .child(editor_row(
            "Rodzaj",
            Some("Ciemny: jasny tekst na ciemnym szkle. Jasny: ciemny tekst na jasnym szkle."),
            choice(&ct.light, &[(false, "Ciemny".into()), (true, "Jasny".into())], set_kind),
        ));
    for t in Token::ALL {
        body = body.child(colour_row(t, &ct, &seeds));
    }
    body = body.child(editor_row(
        "Zacznij od",
        Some("Kopiuje kolory innego motywu do własnego; potem możesz je zmieniać."),
        select("custom-theme-base", &base, &sources, 200.0, move |id| {
            start_from(&id, &list);
        }),
    ));
    if !hints.is_empty() {
        body = body.child(
            column()
                .s(|s| {
                    s.gap(6)
                        .padding(Sides::from((12.0, 16.0)))
                        .border_width(Sides::all(0.0).top(1.0))
                        .border_color("rgba(var(--ink),0.05)")
                })
                .children(hints.into_iter().enumerate().map(|(i, h)| {
                    row()
                        .key(format!("hint-{i}"))
                        .s(|s| s.gap(8).align(Align::Start))
                        .child(icon("alert-circle", 14.0, ui::ORANGE, 2.0))
                        .child(label(h, 12, ui::TEXT).s(|s| s.flex(1).min_w(0)))
                })),
        );
    }
    body = body.child(
        row()
            .s(|s| {
                s.gap(8)
                    .align(Align::Center)
                    .justify(Justify::End)
                    .padding(Sides::from((10.0, 16.0)))
                    .border_width(Sides::all(0.0).top(1.0))
                    .border_color("rgba(var(--ink),0.05)")
            })
            .child(button("Przywróć domyślne kolory", || {
                BASE.with(|b| b.borrow_mut().clear());
                OPEN.with(|o| o.set(None));
                let fresh = CustomTheme::default();
                for t in Token::ALL {
                    set_input_value(&input_id(t), t.get(&fresh));
                }
                edit(|ct| *ct = fresh);
            })),
    );
    column()
        .s(|s| s.gap(10))
        .child(
            row()
                .s(|s| s.gap(12).align(Align::Center))
                .child(
                    column()
                        .s(|s| s.flex(1).min_w(0).gap(2))
                        .child(heading("Własny motyw"))
                        .child(label(
                            "Wybierz kilka kolorów, resztę palety WindowsBar dobierze sam. Każda zmiana od razu włącza własny motyw, więc pasek i to okno pokazują go na żywo. Własny motyw ma swój rodzaj, ustawienie „Tryb kolorów” go nie zmienia.",
                            12,
                            ui::MUTED,
                        )),
                )
                .child(status),
        )
        .child(body)
}

/// The page: a title, a line about where the themes come from, the built-in cards, the custom
/// theme's editor and the user's theme folders.
pub fn themes_page() -> El {
    let current = config::get(|c| c.theme.clone());
    let themes = all();
    let (built_in, own): (Vec<Palette>, Vec<Palette>) = themes
        .iter()
        .filter(|p| p.id != CUSTOM)
        .cloned()
        .partition(|p| !is_user(p.id));
    let cards = |list: Vec<Palette>| {
        row()
            .s(|s| s.gap(12).wrap(true).align(Align::Start))
            .children(list.into_iter().map(|p| {
                let selected = p.id == current;
                card(p, selected)
            }))
    };
    let own_section = if own.is_empty() {
        label(
            "Motyw z plików to folder z plikiem theme.json (i opcjonalnie widgets\\pack.json z kolorami oraz icons\\pack.json z ikonami), w formacie opentaskbar.",
            12,
            ui::MUTED,
        )
    } else {
        cards(own)
    };
    column()
        .s(|s| s.padding(24).gap(16))
        .child(
            column()
                .s(|s| s.gap(4))
                .child(label("Motywy", 26, ui::TEXT).s(|s| s.weight(700)))
                .child(label(
                    "Gotowe palety kolorów i Twój własny motyw. Każdy wbudowany motyw ma wersję ciemną i jasną (Tryb kolorów na stronie Pasek zadań); sześć pochodzi z opentaskbar (licencja MIT). Materiały i krycie ustawisz na stronie Pasek zadań.",
                    13,
                    ui::MUTED,
                )),
        )
        .child(heading("Wbudowane"))
        .child(cards(built_in))
        .child(custom_section(&themes, &current))
        .child(
            row()
                .s(|s| s.gap(8).align(Align::Center))
                .child(heading("Motywy z plików").s(|s| s.flex(1)))
                .child(button("Otwórz folder", || {
                    let dir = user_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    crate::native::desktop::open_uri(&dir.to_string_lossy(), None, "open");
                }))
                .child(button("Odśwież", || {
                    reload_user_themes();
                    crate::theme_packs::apply(&config::get(|c| c.theme.clone()), crate::theme_packs::is_light());
                    crate::ui::window::invalidate_all();
                })),
        )
        .child(own_section)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_kind_swaps_only_mismatched_colours() {
        let mut ct = CustomTheme {
            accent: "#2e9e6a".into(),
            ..CustomTheme::default()
        };
        switch_kind(&mut ct, true);
        assert!(ct.light);
        assert_eq!((ct.surface.as_str(), ct.text.as_str()), ("#ffffff", "#1b1b1b"));
        assert_eq!(ct.accent, "#2e9e6a");
        // A light surface the user already chose stays when the kind follows it.
        let mut ct = CustomTheme {
            surface: "#f5f0e6".into(),
            ..CustomTheme::default()
        };
        switch_kind(&mut ct, true);
        assert_eq!(ct.surface, "#f5f0e6");
        switch_kind(&mut ct, false);
        assert_eq!(ct.surface, "#252b37");
    }

    #[test]
    fn hsl_round_trips() {
        for hex_value in [
            "#0a84ff", "#d9622b", "#000000", "#ffffff", "#808080", "#3f9e62", "#c76ba8",
        ] {
            let c = parse_hex(hex_value).unwrap();
            assert_eq!(hex(from_hsl(to_hsl(c))), hex_value);
        }
        let [h, s, l] = to_hsl(parse_hex("#ff0000").unwrap());
        assert_eq!((h, s, l), (0.0, 1.0, 0.5));
    }
}
