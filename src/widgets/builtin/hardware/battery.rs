//! Port of `src/widgets/builtin/hardware/battery.tsx` and the battery part of `hardware/shared.tsx`:
//! six battery faces. Every one follows Windows' power notifications and hides itself on a desktop
//! without a battery.

use std::cell::RefCell;
use std::rc::Rc;

use crate::menu::MenuItem;
use crate::native::desktop::open_quick_settings;
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::services::system::{battery_watch, system};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::svg::{LineCap, Svg, circle, line, path};
use crate::ui::{Align, Easing, El, Justify, Prop, StateStyle, Transform, column, pressable, row, svg, text, view};
use crate::widgets::ui::{Tile, compact_view};
use crate::widgets::{Category, Ctx, Definition, Meta, define};

use super::{AMBER, metric, ring};

/// The battery as a face shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    percent: u8,
    /// On AC power, as the taskbar battery icon shows the plug.
    plugged: bool,
}

/// The live battery, or demo values in the gallery on a machine without one.
fn battery(preview: bool) -> Reading {
    if demo_battery() {
        return Reading {
            percent: 72,
            plugged: true,
        };
    }
    let b = system().battery;
    if b.has_battery {
        return Reading {
            percent: b.percent.min(100),
            plugged: b.charging,
        };
    }
    Reading {
        percent: if preview { 72 } else { 0 },
        plugged: preview,
    }
}

fn tone(b: Reading) -> &'static str {
    if b.plugged {
        ui::GREEN
    } else if b.percent <= 10 {
        ui::DANGER
    } else if b.percent <= 20 {
        AMBER
    } else {
        ui::GREEN
    }
}

fn label(b: Reading) -> &'static str {
    if !b.plugged {
        "Na baterii"
    } else if b.percent >= 100 {
        "Naładowana"
    } else {
        "Ładowanie"
    }
}

/// The battery tip, worded as the taskbar battery icon's.
fn tip(preview: bool) -> impl Fn() -> Vec<String> + 'static {
    move || {
        let b = battery(preview);
        vec![
            if b.plugged {
                format!(
                    "Bateria: {}% ({}, podłączono do zasilania)",
                    b.percent,
                    if b.percent >= 100 { "naładowana" } else { "ładowanie" }
                )
            } else {
                format!("Bateria: pozostało {}%", b.percent)
            },
            "Kliknięcie: Szybkie ustawienia".into(),
        ]
    }
}

fn menu() -> Vec<Vec<MenuItem>> {
    vec![vec![
        MenuItem::new("Zasilanie i bateria", || launch("ms-settings:powersleep")).icon("settings"),
        MenuItem::new("Oszczędzanie baterii", || launch("ms-settings:batterysaver")).icon("settings"),
    ]]
}

fn no_battery() -> bool {
    !system().battery.has_battery && !demo_battery()
}

/// Development: `WINDOWSBAR_RS_DEMO_BATTERY=1` shows the faces with a demo battery on a desktop.
fn demo_battery() -> bool {
    cfg!(debug_assertions) && std::env::var_os("WINDOWSBAR_RS_DEMO_BATTERY").is_some()
}

/// Lightning bolt, the Windows battery "charging" mark.
pub(super) fn bolt(size: f32, color: Option<&str>) -> El {
    let s = Svg::with_box([0.0, 0.0, 24.0, 24.0])
        .shape(path("M13.5 2 4.5 13.5h6L9.5 22l10-12.5h-6.2L13.5 2Z").fill(color.unwrap_or("#ffd60a")));
    svg(s, size, size)
}

/// "⚡ 100%": the charge, with the bolt beside it while plugged in.
fn percent(b: Reading, size: Option<f64>) -> El {
    let size = size.unwrap_or(ui::tile::lines().primary);
    let mut r = row().s(|s| s.align(Align::Center).gap(2).shrink(0));
    if b.plugged {
        r = r.child(bolt((size - 2.0) as f32, None));
    }
    r.child(
        text(format!("{}%", b.percent))
            .s(move |s| s.font_size(size).weight(700).fg(ui::TEXT).tabular().line_height(1.0)),
    )
}

fn tip_id(ctx: &Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

/// Blinks a flag every `ms` only while the battery charges: the ticker starts on a power
/// notification and stops itself once unplugged, so an idle tile wakes nothing.
fn charge_blink(ctx: &Ctx, ms: u64) -> Store<bool> {
    ctx.hold(battery_watch());
    let state = Store::new(false);
    let ticker: Rc<RefCell<Option<crate::widgets::host::Ticker>>> = Rc::new(RefCell::new(None));
    let (s, t) = (state.clone(), ticker.clone());
    let made = ctx.ticker(ms, move || {
        if system().battery.charging {
            s.update(|v| *v = !*v);
        } else {
            s.set(false);
            if let Some(t) = t.borrow().as_ref() {
                t.stop();
            }
        }
    });
    *ticker.borrow_mut() = Some(made.clone());
    let sync = move || {
        if system().battery.charging && !made.running() {
            made.start();
        }
    };
    sync();
    ctx.hold(on_shell_event(move |e| {
        if matches!(e, ShellEvent::Power) {
            sync();
        }
    }));
    state
}

fn base(kind: &'static str, name: &'static str, description: &'static str) -> Meta {
    Meta {
        kind,
        name,
        description,
        category: Category::System,
    }
}

// ---------------------------------------------------------------- the outline filling up

fn battery_shape(b: Reading, width: f32, height: f32) -> El {
    let inner = width - 4.0;
    let fill = (inner * b.percent as f32 / 100.0).round().max(2.0);
    let mut body = view()
        .s(|s| {
            s.relative()
                .w(width)
                .h(height)
                .radius(4)
                .border_width(1.5)
                .border_color("rgba(var(--ink),0.45)")
                .padding(1)
                .row()
                .align(Align::Center)
        })
        .child(view().s(move |s| {
            s.w(fill)
                .h(height - 5.0)
                .radius(2)
                .bg(tone(b))
                .transition(Prop::Width, 500.0, Easing::EaseOut)
        }));
    if b.plugged {
        body = body.child(
            view()
                .s(|s| {
                    s.absolute()
                        .left(0)
                        .top(0)
                        .w(width - 3.0)
                        .h(height - 3.0)
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(bolt(height - 3.0, Some("#ffffff"))),
        );
    }
    row()
        .s(|s| s.align(Align::Center).gap(1).shrink(0))
        .child(body)
        .child(view().s(move |s| s.w(2).h(height / 2.4).radius(1).bg("rgba(var(--ink),0.45)")))
}

fn battery_fill() -> Definition {
    define(
        base(
            "hardware-battery",
            "Bateria",
            "Naładowanie baterii w ikonie, która się wypełnia, z błyskawicą podczas ładowania.",
        ),
        |ctx| ctx.hold(battery_watch()),
        |_, ctx, preview| {
            let b = battery(preview);
            Tile::new()
                .on_click(open_quick_settings)
                .preview(preview)
                .tip(&tip_id(ctx), tip(preview))
                .child(battery_shape(b, 28.0, 15.0))
                .child(metric(label(b), format!("{}%", b.percent), None, None))
                .build()
        },
    )
    .hidden(|_: &(), _| no_battery())
    .menu(|_: &(), _| menu())
}

// ---------------------------------------------------------------- ring with a spark while plugged

fn battery_ring() -> Definition {
    define(
        base(
            "hardware-battery-ring",
            "Pierścień baterii",
            "Naładowanie w pierścieniu; iskra świeci, gdy laptop jest podłączony.",
        ),
        |ctx| charge_blink(ctx, 700),
        |pulse, ctx, preview| {
            let b = battery(preview);
            let inner = if b.plugged {
                let on = pulse.value();
                view()
                    .s(move |s| {
                        s.opacity(if on { 1.0 } else { 0.45 })
                            .transition(Prop::Opacity, 600.0, Easing::EaseInOut)
                    })
                    .child(bolt(13.0, None))
            } else {
                text(b.percent.to_string()).s(|s| s.font_size(9).weight(700).fg(ui::TEXT).tabular())
            };
            Tile::new()
                .lead_round()
                .on_click(open_quick_settings)
                .preview(preview)
                .tip(&tip_id(ctx), tip(preview))
                .child(ring(b.percent as f64 / 100.0, tone(b), None, None, Some(inner)))
                .child(metric(
                    if b.plugged { "Podłączono" } else { "Bateria" },
                    format!("{}%", b.percent),
                    None,
                    None,
                ))
                .build()
        },
    )
    .hidden(|_: &Store<bool>, _| no_battery())
    .menu(|_: &Store<bool>, _| menu())
}

// ---------------------------------------------------------------- a tank whose water level is the charge

/// Water colours: blue normally, amber when low, red when critical (charging keeps it blue).
fn water_colors(b: Reading) -> (&'static str, &'static str) {
    if !b.plugged && b.percent <= 10 {
        ("#ff453a", "#ff8a80")
    } else if !b.plugged && b.percent <= 20 {
        ("#ff9f0a", "#ffc46b")
    } else {
        ("#3d8cff", "#6aaeff")
    }
}

/// Top edge of the water: two gentle wave crests across the tank, as one closed shape down to the floor.
fn water_path(size: f32, level: f32) -> String {
    let y = size * (1.0 - level);
    let amp = (size * 0.05).min(2.6);
    let q = size / 4.0;
    format!(
        "M 0 {y:.2} C {:.2} {:.2} {:.2} {:.2} {:.2} {y:.2} S {:.2} {:.2} {size} {y:.2} L {size} {size} L 0 {size} Z",
        q * 0.5,
        y - amp,
        q * 1.5,
        y - amp,
        q * 2.0,
        q * 3.5,
        y + amp
    )
}

fn battery_liquid() -> Definition {
    define(
        base(
            "hardware-battery-liquid",
            "Płynna bateria",
            "Kwadrat, który wypełnia się wodą do poziomu naładowania, z liczbą i błyskawicą po podłączeniu.",
        ),
        |ctx| ctx.hold(battery_watch()),
        |_, _, preview| {
            let b = battery(preview);
            let size = ui::tile::height() as f32;
            let (water, air) = water_colors(b);
            // Kept a little below the top at 100 % so the wave still shows, and visible at 0 %.
            let level = 0.06 + 0.82 * (b.percent as f32 / 100.0);
            let t = (size * 0.36).round();
            let mut overlay = row().s(|s| {
                s.absolute()
                    .left(0)
                    .top(0)
                    .w(size)
                    .h(size)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .gap(2)
            });
            if b.plugged {
                overlay = overlay.child(bolt((t * 0.85).round(), Some("#ffffff")));
            }
            overlay = overlay.child(
                text(b.percent.to_string())
                    .s(move |s| s.font_size(t).weight(800).fg("#ffffff").tabular().line_height(1.0)),
            );
            pressable()
                .on_click(open_quick_settings)
                .s(|s| {
                    // Its own colours fill the whole tile: the hover only dims it a little.
                    s.relative()
                        .w(size)
                        .h(size)
                        .radius((size * 0.24).round())
                        .clip()
                        .bg(air)
                        .shrink(0)
                        .cursor(crate::ui::Cursor::Pointer)
                        .opacity(1)
                        .hover(StateStyle::new().opacity(0.9))
                        .active(StateStyle::new().transform(Transform::scale(0.96)))
                        .transition(Prop::Opacity, 140.0, Easing::EaseOut)
                })
                .child(svg(
                    Svg::with_box([0.0, 0.0, size, size]).shape(path(&water_path(size, level)).fill(water)),
                    size,
                    size,
                ))
                .child(overlay)
        },
    )
    .hidden(|_: &(), _| no_battery())
    .menu(|_: &(), _| menu())
}

// ---------------------------------------------------------------- 12 cells

const CELLS: usize = 12;

fn battery_core() -> Definition {
    define(
        base(
            "hardware-battery-core",
            "Ogniwa baterii",
            "Dwanaście ogniw świeci według naładowania; następne miga podczas ładowania.",
        ),
        |ctx| charge_blink(ctx, 600),
        |blink, ctx, preview| {
            let b = battery(preview);
            let lit = ((b.percent as f32 / 100.0) * CELLS as f32).round() as usize;
            let tone = tone(b);
            let h = (ui::tile::height() as f32 - 16.0).min(18.0);
            // Compact (side-edge column): the cells lie flat and stack, filling from the bottom.
            let compact = compact_view(preview);
            let blink = blink.value();
            let cells = (0..CELLS).map(|k| {
                let i = if compact { CELLS - 1 - k } else { k };
                let on = i < lit;
                let charging = b.plugged && i == lit && lit < CELLS;
                view().key(i.to_string()).s(move |s| {
                    s.w(if compact { 18 } else { 4 })
                        .h(if compact { 2.0 } else { h })
                        .radius(1.5)
                        .bg(if on || (charging && blink) { tone } else { ui::TRACK })
                        .opacity(if charging && blink { 0.6 } else { 1.0 })
                        .transition(Prop::Background, 300.0, Easing::EaseOut)
                })
            });
            let strip = if compact {
                column().s(|s| s.gap(1).align(Align::Center))
            } else {
                row().s(|s| s.gap(2).align(Align::Center))
            };
            Tile::new()
                .gap(8)
                .on_click(open_quick_settings)
                .preview(preview)
                .tip(&tip_id(ctx), tip(preview))
                .child(strip.children(cells))
                .child(percent(b, None))
                .build()
        },
    )
    .hidden(|_: &Store<bool>, _| no_battery())
    .menu(|_: &Store<bool>, _| menu())
}

// ---------------------------------------------------------------- dot matrix

const DOT_COLS: usize = 10;
const DOT_ROWS: usize = 3;

fn battery_dots() -> Definition {
    define(
        base(
            "hardware-battery-dots",
            "Bateria w kropkach",
            "Matryca kropek, która wypełnia się od lewej do prawej według naładowania.",
        ),
        |ctx| ctx.hold(battery_watch()),
        |_, ctx, preview| {
            let b = battery(preview);
            let total = DOT_COLS * DOT_ROWS;
            let lit = ((b.percent as f32 / 100.0) * total as f32).round() as usize;
            let tone = tone(b);
            let (dot, gap) = (4.0f32, 2.5f32);
            let w = DOT_COLS as f32 * dot + (DOT_COLS as f32 - 1.0) * gap;
            let h = DOT_ROWS as f32 * dot + (DOT_ROWS as f32 - 1.0) * gap;
            let mut s = Svg::with_box([0.0, 0.0, w, h]);
            for i in 0..total {
                // Column by column, bottom to top, like a filling tank.
                let col = (i / DOT_ROWS) as f32;
                let r = (DOT_ROWS - 1 - i % DOT_ROWS) as f32;
                s =
                    s.shape(
                        circle(col * (dot + gap) + dot / 2.0, r * (dot + gap) + dot / 2.0, dot / 2.0)
                            .fill(if i < lit { tone } else { ui::TRACK }),
                    );
            }
            Tile::new()
                .gap(8)
                .on_click(open_quick_settings)
                .preview(preview)
                .tip(&tip_id(ctx), tip(preview))
                .child(svg(s, w, h))
                .child(percent(b, None))
                .build()
        },
    )
    .hidden(|_: &(), _| no_battery())
    .menu(|_: &(), _| menu())
}

// ---------------------------------------------------------------- E–F fuel gauge

fn battery_gauge() -> Definition {
    define(
        base(
            "hardware-battery-gauge",
            "Wskaźnik baterii",
            "Wskazówka jak w baku: od E (pusta) do F (pełna).",
        ),
        |ctx| ctx.hold(battery_watch()),
        |_, ctx, preview| {
            let b = battery(preview);
            let w = 44.0f32;
            let h = (ui::tile::height() as f32 - 10.0).min(26.0);
            let (cx, cy) = (w / 2.0, h - 3.0);
            let r = (w / 2.0 - 4.0).min(h - 6.0);
            let pi = std::f32::consts::PI;
            // 180° (E, left) to 0° (F, right).
            let angle = pi * (1.0 - b.percent as f32 / 100.0);
            let (nx, ny) = (cx + (r - 2.0) * angle.cos(), cy - (r - 2.0) * angle.sin());
            let mut s = Svg::with_box([0.0, 0.0, w, h])
                .shape(
                    path(&format!("M {} {cy} A {r} {r} 0 0 1 {} {cy}", cx - r, cx + r))
                        .fill("none")
                        .stroke(ui::TRACK)
                        .stroke_width(3.0)
                        .cap(LineCap::Round),
                )
                .shape(
                    path(&format!(
                        "M {} {cy} A {r} {r} 0 0 1 {:.2} {:.2}",
                        cx - r,
                        cx + r * (pi * 0.8).cos(),
                        cy - r * (pi * 0.8).sin()
                    ))
                    .fill("none")
                    .stroke(ui::DANGER)
                    .stroke_opacity(0.8)
                    .stroke_width(3.0)
                    .cap(LineCap::Round),
                );
            for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                let a = pi * (1.0 - t);
                s = s.shape(
                    line(
                        cx + r * a.cos(),
                        cy - r * a.sin(),
                        cx + (r - 4.0) * a.cos(),
                        cy - (r - 4.0) * a.sin(),
                    )
                    .stroke(ui::MUTED)
                    .stroke_width(1.0),
                );
            }
            s = s
                .shape(
                    line(cx, cy, nx, ny)
                        .stroke(tone(b))
                        .stroke_width(2.0)
                        .cap(LineCap::Round),
                )
                .shape(circle(cx, cy, 2.5).fill(ui::TEXT));
            let gauge = svg(s, w, h);
            let letter =
                |l: &str, color: &'static str| text(l.to_string()).s(move |s| s.font_size(9).weight(700).fg(color));
            // Minimal (side-edge column): the gauge alone.
            Tile::new()
                .icon(gauge.clone())
                .value(format!("{}%", b.percent), None)
                .gap(6)
                .on_click(open_quick_settings)
                .preview(preview)
                .tip(&tip_id(ctx), tip(preview))
                .child(letter("E", ui::DANGER))
                .child(gauge)
                .child(letter("F", ui::MUTED))
                .child(percent(b, None))
                .build()
        },
    )
    .hidden(|_: &(), _| no_battery())
    .menu(|_: &(), _| menu())
}

/// The battery faces, in the gallery's order.
pub fn definitions() -> Vec<Definition> {
    vec![
        battery_fill(),
        battery_ring(),
        battery_liquid(),
        battery_core(),
        battery_dots(),
        battery_gauge(),
    ]
}
