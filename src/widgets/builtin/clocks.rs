//! Port of `src/widgets/builtin/clocks/`: the clock faces (big digits, split-flap, seven-segment,
//! analog, world clocks, a world time) and the calendar faces (date, day page, today, the week),
//! all in Windows' regional formats and moved on the shared clock.

use std::rc::Rc;

use serde_json::{Map, Value, json};
use windows::Win32::Foundation::SYSTEMTIME;

use crate::config::on_config_saved;
use crate::menu::MenuItem;
use crate::native::clocks::{ZONE_OPTIONS, ZoneTime, first_day_of_week, utc_label, zone_time};
use crate::native::desktop::open_notification_center;
use crate::native::locale_format::{format_date, format_date_picture, format_day_month, format_time, utc_time};
use crate::services::clock::local::{from_local, local_time};
use crate::services::clock::{ClockUnit, next_boundary, now_ms, on_clock};
use crate::services::clock_tooltip::clock_tip;
use crate::services::weather::{weather, weather_label, weather_poller};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::svg::{LineCap, Svg, circle, line, polygon};
use crate::ui::{Align, El, Justify, Sides, Style, column, row, svg, text, view};
use crate::widgets::ui::{Tile, compact_view, day_mark};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// The analog face's second hand and its centre: terracotta, a decoration, the same on every theme.
const SECOND_HAND: &str = "#d97757";

// ---------------------------------------------------------------- shared

/// The moment the face shows, moved on the shared clock at each boundary of `unit` (the coarsest
/// the face shows: seconds, minutes, or the day for date-only faces) while the dock is visible.
fn clock_state(ctx: &Ctx, unit: impl Fn(&Ctx) -> ClockUnit + 'static) -> Store<f64> {
    let state = Store::new(now_ms());
    let s = state.clone();
    let c = ctx.clone();
    let sub = Rc::new(on_clock(
        Rc::new(move |now, covered| {
            if covered {
                None
            } else {
                Some(next_boundary(unit(&c), now))
            }
        }),
        move |now| s.set(now),
    ));
    // "Show seconds" toggled in the settings: re-plan at once instead of at the next minute.
    let s2 = sub.clone();
    ctx.hold(on_config_saved(move || s2.update()));
    ctx.on_dispose(move || sub.cancel());
    state
}

fn seconds_or_minutes(ctx: &Ctx) -> ClockUnit {
    if ctx.get("showSeconds") == Value::Bool(true) {
        ClockUnit::Second
    } else {
        ClockUnit::Minute
    }
}

/// A fixed demo moment for the gallery previews: 10:09:30, the watchmaker's pose.
fn demo_now() -> f64 {
    let mut t = local_time(now_ms());
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = (10, 9, 30, 0);
    from_local(&t)
}

fn hour_format_setting() -> Setting {
    Setting::choice(
        "hourFormat",
        "Format godziny",
        &[
            ("system", "Z Windows (format regionalny)"),
            ("24", "24-godzinny"),
            ("12", "12-godzinny"),
        ],
    )
}

/// The 24-hour Windows format? Read from the user's short time picture via a probe at 13:00.
fn system_is_24h() -> bool {
    let probe = SYSTEMTIME {
        wYear: 2000,
        wMonth: 1,
        wDay: 1,
        wHour: 13,
        ..Default::default()
    };
    format_time(from_local(&probe), false, false).contains("13")
}

struct Parts {
    hh: String,
    mm: String,
    ss: String,
    suffix: &'static str,
}

fn fields(ms: f64, utc: bool) -> SYSTEMTIME {
    if utc { utc_time(ms) } else { local_time(ms) }
}

/// Hours, minutes, seconds and an AM/PM suffix for the faces that draw digits themselves. "system"
/// follows Windows' regional format; `utc` reads the UTC fields (zones).
fn clock_parts(ms: f64, format: &str, utc: bool) -> Parts {
    let t = fields(ms, utc);
    let twelve = format == "12" || (format == "system" && !system_is_24h());
    let h = if twelve {
        match t.wHour % 12 {
            0 => 12,
            h => h,
        }
    } else {
        t.wHour
    };
    Parts {
        hh: if twelve { h.to_string() } else { format!("{h:02}") },
        mm: format!("{:02}", t.wMinute),
        ss: format!("{:02}", t.wSecond),
        suffix: match (twelve, t.wHour < 12) {
            (false, _) => "",
            (true, true) => "AM",
            (true, false) => "PM",
        },
    }
}

/// Text time: Windows' own formatting for "system", else HH:MM(:SS) [AM/PM].
fn time_text(ms: f64, format: &str, seconds: bool, utc: bool) -> String {
    if format == "system" || format.is_empty() {
        return format_time(ms, seconds, utc);
    }
    let p = clock_parts(ms, format, utc);
    let mut s = format!("{}:{}", p.hh, p.mm);
    if seconds {
        s.push(':');
        s.push_str(&p.ss);
    }
    if !p.suffix.is_empty() {
        s.push(' ');
        s.push_str(p.suffix);
    }
    s
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Windows' weekday name in the user's language: "ddd" → "Seg", "dddd" → "Segunda-feira".
fn weekday_name(ms: f64, long: bool) -> String {
    capital(format_date_picture(ms, if long { "dddd" } else { "ddd" }).trim_end_matches('.'))
}

/// Windows' month name: "MMM" → "Nov", "MMMM" → "Novembro".
fn month_name(ms: f64, long: bool) -> String {
    capital(format_date_picture(ms, if long { "MMMM" } else { "MMM" }).trim_end_matches('.'))
}

/// Menu entries every clock widget shares, the same targets as the Windows clock.
fn clock_menu() -> Vec<Vec<MenuItem>> {
    vec![vec![
        MenuItem::new("Powiadomienia i kalendarz", open_notification_center).icon("bell"),
        MenuItem::new("Otwórz Zegar Windows", || launch("ms-clock:")).icon("bell"),
        MenuItem::new("Dostosuj datę i godzinę", || launch("ms-settings:dateandtime")).icon("settings"),
    ]]
}

fn zone_choices() -> Vec<(&'static str, &'static str)> {
    ZONE_OPTIONS.iter().map(|z| (z.value, z.label)).collect()
}

/// A dark analog face: hour ticks, hour and minute hands, an optional orange second hand.
fn analog_face(size: f32, ms: f64, utc: bool, seconds: bool, quarters: bool) -> El {
    let t = fields(ms, utc);
    let (h, m, s) = (t.wHour as f32, t.wMinute as f32, t.wSecond as f32);
    let (hour, minute, second) = (((h % 12.0) + m / 60.0) * 30.0, (m + s / 60.0) * 6.0, s * 6.0);
    let c = size / 2.0;
    let r = c - 1.0;
    let at = |deg: f32, len: f32| {
        let rad = deg.to_radians();
        (c + rad.sin() * len, c - rad.cos() * len)
    };
    let hand = |deg: f32, len: f32, width: f32, color: &str| {
        let (x, y) = at(deg, len);
        line(c, c, x, y).stroke(color).stroke_width(width).cap(LineCap::Round)
    };
    let mut face = Svg::with_box([0.0, 0.0, size, size]).shape(
        circle(c, c, r)
            .fill("#0a0a0c")
            .stroke("rgba(var(--ink),0.12)")
            .stroke_width(1.0),
    );
    for i in 0..12 {
        let major = i % 3 == 0;
        if quarters && !major {
            continue;
        }
        let (x1, y1) = at(i as f32 * 30.0, r - 2.0);
        let (x2, y2) = at(i as f32 * 30.0, r - if major { size * 0.16 } else { size * 0.09 });
        face = face.shape(
            line(x1, y1, x2, y2)
                .stroke(if major { ui::TEXT } else { ui::FAINT })
                .stroke_width(if major { (size * 0.045).max(1.2) } else { 1.0 })
                .cap(LineCap::Round),
        );
    }
    face = face
        .shape(hand(hour, r * 0.5, (size * 0.07).max(1.6), ui::TEXT))
        .shape(hand(minute, r * 0.78, (size * 0.045).max(1.2), ui::TEXT));
    if seconds {
        let (sx, sy) = at(second, r * 0.84);
        let (tx, ty) = at(second + 180.0, r * 0.18);
        face = face.shape(
            line(tx, ty, sx, sy)
                .stroke(SECOND_HAND)
                .stroke_width(1.0)
                .cap(LineCap::Round),
        );
    }
    face = face.shape(circle(c, c, (size * 0.05).max(1.4)).fill(if seconds { SECOND_HAND } else { ui::TEXT }));
    svg(face, size, size)
}

/// Segments a..g lit for each digit (a top, b top-right, c bottom-right, d bottom, e bottom-left,
/// f top-left, g middle).
fn lit_segments(digit: char) -> &'static str {
    match digit {
        '0' => "abcdef",
        '1' => "bc",
        '2' => "abged",
        '3' => "abgcd",
        '4' => "fgbc",
        '5' => "afgcd",
        '6' => "afgedc",
        '7' => "abc",
        '8' => "abcdefg",
        '9' => "abcdfg",
        _ => "",
    }
}

/// One seven-segment digit, `h` tall, lit segments in `color` over faint unlit ones.
fn segment_digit(digit: char, h: f32, color: &str) -> El {
    let w = h * 0.55;
    let t = (h * 0.12).max(2.0);
    let g = t * 0.18;
    let mid = h / 2.0;
    let hz = |y: f32| {
        format!(
            "{},{y} {},{} {},{} {},{y} {},{} {},{}",
            t / 2.0 + g,
            t + g,
            y - t / 2.0,
            w - t - g,
            y - t / 2.0,
            w - t / 2.0 - g,
            w - t - g,
            y + t / 2.0,
            t + g,
            y + t / 2.0
        )
    };
    let vt = |x: f32, y1: f32, y2: f32| {
        format!(
            "{x},{} {},{} {},{} {x},{} {},{} {},{}",
            y1 + g,
            x + t / 2.0,
            y1 + t / 2.0 + g,
            x + t / 2.0,
            y2 - t / 2.0 - g,
            y2 - g,
            x - t / 2.0,
            y2 - t / 2.0 - g,
            x - t / 2.0,
            y1 + t / 2.0 + g
        )
    };
    let shapes = [
        ('a', hz(t / 2.0)),
        ('g', hz(mid)),
        ('d', hz(h - t / 2.0)),
        ('f', vt(t / 2.0, t / 2.0, mid)),
        ('b', vt(w - t / 2.0, t / 2.0, mid)),
        ('e', vt(t / 2.0, mid, h - t / 2.0)),
        ('c', vt(w - t / 2.0, mid, h - t / 2.0)),
    ];
    let lit = lit_segments(digit);
    let mut s = Svg::with_box([0.0, 0.0, w, h]);
    for (k, pts) in shapes {
        s = s.shape(polygon(&pts).fill(if lit.contains(k) {
            color
        } else {
            "rgba(var(--ink),0.06)"
        }));
    }
    svg(s, w, h)
}

/// Two stacked colon dots for the digit clocks.
fn colon(h: f32, color: &str, on: bool) -> El {
    let d = (h * 0.12).round().max(2.0);
    let dot = || view().s(|s| s.w(d).h(d).radius(d / 2.0).bg(color));
    column()
        .s(|s| {
            s.h(h)
                .justify(Justify::Center)
                .gap((h * 0.22).round())
                .opacity(if on { 1.0 } else { 0.25 })
        })
        .child(dot())
        .child(dot())
}

/// A small muted caption line.
fn caption(t: impl Into<String>, color: Option<&str>, size: Option<f64>) -> El {
    let size = size.unwrap_or(ui::tile::lines().secondary - 1.0);
    let color = color.unwrap_or(ui::MUTED).to_string();
    text(t).s(move |s| {
        s.font_size(size)
            .weight(600)
            .fg(color.as_str())
            .tabular()
            .line_height(1.1)
    })
}

fn big_text(t: impl Into<String>, size: f64, weight: u16, color: &str, line_height: f64) -> El {
    let color = color.to_string();
    text(t).s(move |s| {
        s.font_size(size)
            .weight(weight)
            .fg(color.as_str())
            .tabular()
            .line_height(line_height)
    })
}

fn tile(ctx: &Ctx, preview: bool, tip: impl Fn() -> Vec<String> + 'static) -> Tile {
    Tile::new()
        .preview(preview)
        .on_click(open_notification_center)
        .tip(&format!("tip:{}", ctx.instance_id()), tip)
}

// ---------------------------------------------------------------- digital faces

/// The clock's date line in the chosen style, from Windows' regional formats.
fn date_text(now: f64, style: &str) -> String {
    match style {
        "short" => format_date(now, false),
        "long" => format_date(now, true),
        "dayMonth" => format!(
            "{}, {} {}",
            weekday_name(now, false),
            local_time(now).wDay,
            month_name(now, false).to_lowercase()
        ),
        _ => format!("{}, {}", weekday_name(now, false), format_date(now, false)),
    }
}

fn clock_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-clock",
            name: "Zegar",
            description: "Duża godzina z sekundami i data, w formacie Windows albo 12/24 h.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, seconds_or_minutes),
        |state, ctx, preview| {
            let now = state.value();
            // Compact (side-edge column): the time over day and month, as Windows' vertical taskbar clock.
            let compact = compact_view(preview);
            let show_date = ctx.get("showDate") != Value::Bool(false);
            let l = ui::tile::lines();
            let big = if compact {
                l.primary
            } else {
                (ui::tile::height() * if show_date { 0.4 } else { 0.5 }).round()
            };
            let mut col = column().s(|s| s.align(Align::Center).gap(0)).child(big_text(
                time_text(
                    now,
                    &ctx.get_str("hourFormat"),
                    ctx.get_bool("showSeconds") && !compact,
                    false,
                ),
                big,
                700,
                ui::TEXT,
                1.05,
            ));
            if show_date {
                let d = if compact {
                    format_day_month(now)
                } else {
                    date_text(now, &ctx.get_str("dateStyle"))
                };
                col = col.child(big_text(d, l.secondary - 1.0, 500, ui::MUTED, 1.1));
            }
            tile(ctx, preview, clock_tip).padding(Sides::x(12.0)).child(col).build()
        },
    )
    .config(|| obj(json!({ "hourFormat": "system", "showSeconds": true, "showDate": true, "dateStyle": "weekday" })))
    .settings(vec![
        hour_format_setting(),
        Setting::toggle("showSeconds", "Pokazuj sekundy"),
        Setting::toggle("showDate", "Pokazuj datę"),
        Setting::choice(
            "dateStyle",
            "Format daty",
            &[
                ("weekday", "Dzień tygodnia i krótka data (śr., 18.11.2026)"),
                ("short", "Krótka data Windows (18.11.2026)"),
                ("dayMonth", "Dzień tygodnia, dzień i miesiąc (śr., 18 lis)"),
                ("long", "Długa data Windows"),
            ],
        )
        .describe("Daty w formacie regionalnym Windows.")
        .when(|c| c.get("showDate") != Some(&Value::Bool(false))),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// One split-flap card: dark halves split by a hairline, the digit across both.
fn flap(t: char, h: f32) -> El {
    let w = (h * 0.68).round();
    view()
        .s(|s| {
            s.w(w)
                .h(h)
                .radius(4)
                .bg("#2a2a2e")
                .align(Align::Center)
                .justify(Justify::Center)
                .clip()
        })
        .child(view().s(|s| s.absolute().left(0).right(0).top(0).h(h / 2.0).bg("#323237")))
        .child(big_text(t.to_string(), (h * 0.78).round() as f64, 700, ui::TEXT, 1.0))
        .child(view().s(|s| s.absolute().left(0).right(0).top(h / 2.0 - 0.5).h(1).bg("#0c0c0e")))
}

fn padded(s: &str) -> Vec<char> {
    format!("{s:>2}").chars().collect()
}

fn flip_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-flip",
            name: "Zegar klapkowy",
            description: "Cyfry na obracanych klapkach, jak tablica na lotnisku.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, seconds_or_minutes),
        |state, ctx, preview| {
            let p = clock_parts(state.value(), &ctx.get_str("hourFormat"), false);
            let h = (ui::tile::height() - 12.0).round() as f32;
            let pair = |s: &str, size: f32| {
                row()
                    .s(|st| st.gap(2))
                    .children(padded(s).into_iter().map(|c| flap(c, size)))
            };
            // Minimal (side-edge column): the hours over the minutes.
            let stacked = column()
                .s(|s| s.gap(2).align(Align::Center))
                .child(pair(&p.hh, 16.0))
                .child(pair(&p.mm, 16.0));
            let seconds = ctx.get_bool("showSeconds");
            let mut t = tile(ctx, preview, clock_tip)
                .icon(stacked)
                .padding(Sides::x(6.0))
                .gap(4)
                .child(pair(&p.hh, h))
                .child(colon(h, ui::MUTED, true))
                .child(pair(&p.mm, h));
            if seconds {
                t = t.child(colon(h, ui::MUTED, true)).child(pair(&p.ss, h));
            }
            if !p.suffix.is_empty() {
                t = t.child(big_text(p.suffix, 9.0, 700, ui::MUTED, 1.2));
            }
            t.build()
        },
    )
    .config(|| obj(json!({ "hourFormat": "system", "showSeconds": false })))
    .settings(vec![
        hour_format_setting(),
        Setting::toggle("showSeconds", "Pokazuj sekundy"),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn segment_color(name: &str) -> &'static str {
    match name {
        "red" => ui::DANGER,
        "blue" => ui::BLUE,
        "orange" => ui::ORANGE,
        _ => ui::GREEN,
    }
}

fn segment_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-segment",
            name: "Zegar segmentowy",
            description: "Cyfry siedmiosegmentowe z dniem tygodnia i datą.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, seconds_or_minutes),
        |state, ctx, preview| {
            let now = state.value();
            let p = clock_parts(now, &ctx.get_str("hourFormat"), false);
            let color = segment_color(&ctx.get_str("color"));
            let h = (ui::tile::height() * 0.56).round() as f32;
            let digits = |s: &str, size: f32| {
                padded(s)
                    .into_iter()
                    .map(move |c| segment_digit(c, size, color))
                    .collect::<Vec<_>>()
            };
            // Minimal (side-edge column): the hours over the minutes.
            let stacked = column()
                .s(|s| s.gap(3).align(Align::Center))
                .child(row().s(|s| s.gap(2)).children(digits(&p.hh, 15.0)))
                .child(row().s(|s| s.gap(2)).children(digits(&p.mm, 15.0)));
            let blink_on = !ctx.get_bool("showSeconds") || local_time(now).wSecond.is_multiple_of(2);
            let mut lines = column()
                .s(|s| s.gap(0))
                .child(big_text(weekday_name(now, false).to_uppercase(), 9.0, 700, color, 1.15))
                .child(big_text(
                    format!("{} {}", local_time(now).wDay, month_name(now, false).to_uppercase()),
                    9.0,
                    600,
                    ui::MUTED,
                    1.15,
                ));
            if !p.suffix.is_empty() {
                lines = lines.child(big_text(p.suffix, 9.0, 600, ui::MUTED, 1.15));
            }
            tile(ctx, preview, clock_tip)
                .icon(stacked)
                .padding(Sides::x(10.0))
                .gap(8)
                .background("#0a0a0c")
                .child(
                    row()
                        .s(|s| s.gap(3).align(Align::Center))
                        .children(digits(&p.hh, h))
                        .child(colon(h, color, blink_on))
                        .children(digits(&p.mm, h)),
                )
                .child(lines)
                .build()
        },
    )
    .config(|| obj(json!({ "hourFormat": "system", "color": "green", "showSeconds": false })))
    .settings(vec![
        hour_format_setting(),
        Setting::toggle("showSeconds", "Migający dwukropek co sekundę"),
        Setting::choice(
            "color",
            "Kolor",
            &[
                ("green", "Zielony"),
                ("red", "Czerwony"),
                ("blue", "Niebieski"),
                ("orange", "Pomarańczowy"),
            ],
        ),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

// ---------------------------------------------------------------- analog and world faces

/// A zone's time, or (gallery only) a demo one so the preview is never empty.
fn zone_or_demo(value: &str, now: f64, preview: bool, demo: (&str, i32)) -> Option<ZoneTime> {
    let z = zone_time(value, now);
    if z.is_some() || !preview {
        return z;
    }
    Some(ZoneTime {
        label: demo.0.into(),
        offset: demo.1,
        wall: now + demo.1 as f64 * 60_000.0,
    })
}

/// "jutro"/"wczoraj" when the zone's date differs from the local one.
fn day_shift(z: &ZoneTime, now: f64) -> &'static str {
    let there = utc_time(z.wall);
    let here = local_time(now);
    let (a, b) = (
        (there.wYear, there.wMonth, there.wDay),
        (here.wYear, here.wMonth, here.wDay),
    );
    if a > b {
        "jutro"
    } else if a < b {
        "wczoraj"
    } else {
        ""
    }
}

fn analog_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-analog",
            name: "Minimalistyczny analogowy",
            description: "Wskazówki i znaczniki godzin na ciemnej tarczy.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, seconds_or_minutes),
        |state, ctx, preview| {
            let size = (ui::tile::height() - 6.0).round() as f32;
            let now = if preview { demo_now() } else { state.value() };
            tile(ctx, preview, clock_tip)
                .padding(Sides::x(3.0))
                .child(analog_face(
                    size,
                    now,
                    false,
                    ctx.get_bool("showSeconds"),
                    ctx.get_str("ticks") == "quarters",
                ))
                .build()
        },
    )
    .config(|| obj(json!({ "showSeconds": true, "ticks": "all" })))
    .settings(vec![
        Setting::toggle("showSeconds", "Wskazówka sekundowa"),
        Setting::choice(
            "ticks",
            "Znaczniki",
            &[("all", "Wszystkie godziny"), ("quarters", "Tylko 12, 3, 6 i 9")],
        ),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

const DEMOS: [(&str, i32); 3] = [("Nowy Jork", -240), ("Londyn", 60), ("Tokio", 540)];

fn world_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-world",
            name: "Zegary świata",
            description: "Trzy analogowe tarcze dla wybranych stref czasowych.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, |_| ClockUnit::Minute),
        |state, ctx, preview| {
            let now = state.value();
            // City names under the faces need a 36 px tile; on the 40 px bar the faces fill the
            // tile and the names are in the tooltip.
            let tile_h = ui::tile::height();
            let labels = tile_h >= 34.0;
            let size = (if labels { tile_h - 17.0 } else { tile_h - 6.0 }).round() as f32;
            let zones: Vec<Option<ZoneTime>> = ["zone1", "zone2", "zone3"]
                .iter()
                .enumerate()
                .map(|(i, k)| zone_or_demo(&ctx.get_str(k), now, preview, DEMOS[i]))
                .collect();
            let tip_zones = zones.clone();
            let tip = move || {
                tip_zones
                    .iter()
                    .flatten()
                    .map(|z| {
                        let shift = day_shift(z, now);
                        let shift = if shift.is_empty() {
                            String::new()
                        } else {
                            format!(" · {shift}")
                        };
                        format!(
                            "{}: {} ({}){shift}",
                            z.label,
                            time_text(z.wall, "system", false, true),
                            utc_label(z.offset)
                        )
                    })
                    .collect()
            };
            let width = if labels { size.max(34.0) } else { size };
            let faces = zones.into_iter().map(|z| match z {
                Some(z) => {
                    let mut col = column()
                        .s(|s| s.align(Align::Center).gap(1).w(width))
                        .child(analog_face(size, z.wall, true, false, true));
                    if labels {
                        let name: String = if z.label.chars().count() > 9 {
                            z.label.chars().take(8).collect::<String>() + "…"
                        } else {
                            z.label.clone()
                        };
                        col = col.child(big_text(name, 8.0, 600, ui::MUTED, 1.0));
                    }
                    col
                }
                None => column()
                    .s(|s| s.align(Align::Center).w(size.max(34.0)))
                    .child(caption("—", None, None)),
            });
            tile(ctx, preview, tip)
                .padding(Sides::x(8.0))
                .gap(8)
                .children(faces)
                .build()
        },
    )
    .config(|| obj(json!({ "zone1": "America/New_York", "zone2": "Europe/London", "zone3": "Asia/Tokyo" })))
    .settings(vec![
        Setting::choice("zone1", "Strefa 1", &zone_choices()),
        Setting::choice("zone2", "Strefa 2", &zone_choices()),
        Setting::choice("zone3", "Strefa 3", &zone_choices()),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn world_time_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-world-time",
            name: "Czas na świecie",
            description: "Dodatkowe miasto dużymi cyframi, z przesunięciem względem UTC.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, |_| ClockUnit::Minute),
        |state, ctx, preview| {
            let now = state.value();
            let z = zone_or_demo(&ctx.get_str("zone"), now, preview, DEMOS[2]);
            let shift = z.as_ref().map_or("", |z| day_shift(z, now));
            let mut top = row().s(|s| s.gap(5).align(Align::End)).child(big_text(
                z.as_ref().map_or("--:--".into(), |z| {
                    time_text(z.wall, &ctx.get_str("hourFormat"), false, true)
                }),
                (ui::tile::height() * 0.42).round(),
                700,
                ui::TEXT,
                1.05,
            ));
            if !shift.is_empty() {
                top = top.child(caption(shift, Some(ui::ORANGE), None));
            }
            let below = z.as_ref().map_or("Strefa niedostępna".into(), |z| {
                format!("{} · {}", z.label, utc_label(z.offset))
            });
            tile(ctx, preview, clock_tip)
                .padding(Sides::x(12.0))
                .child(column().s(|s| s.gap(0)).child(top).child(caption(below, None, None)))
                .build()
        },
    )
    .config(|| obj(json!({ "zone": "windows:0", "hourFormat": "system" })))
    .settings(vec![
        Setting::choice("zone", "Miasto", &zone_choices())
            .describe("Dodatkowe zegary pochodzą z Ustawienia > Data i godzina."),
        hour_format_setting(),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
    .hidden(|_: &Store<f64>, ctx| zone_time(&ctx.get_str("zone"), now_ms()).is_none())
}

// ---------------------------------------------------------------- calendar faces

/// The current temperature, or a demo one in the gallery before the first fetch.
fn temperature(preview: bool) -> String {
    let w = weather();
    if w.ready {
        format!("{}°", w.temperature)
    } else if preview {
        "24°".into()
    } else {
        "–".into()
    }
}

fn conditions(preview: bool) -> String {
    let w = weather();
    if w.ready {
        weather_label(w.code).into()
    } else if preview {
        "Bezchmurnie".into()
    } else {
        String::new()
    }
}

/// Windows' long date, split into the weekday and the rest when the format starts with it.
fn long_date(ms: f64) -> (String, String) {
    let t = format_date(ms, true);
    match t.find(", ") {
        Some(i) if i > 0 => (capital(&t[..i]), t[i + 2..].to_string()),
        _ => (weekday_name(ms, true), t),
    }
}

fn date_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-date",
            name: "Data",
            description: "Pełna data dużymi literami, w długim formacie Windows.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, |_| ClockUnit::Day),
        |state, ctx, preview| {
            let now = state.value();
            let (head, rest) = long_date(now);
            let l = ui::tile::lines();
            tile(ctx, preview, clock_tip)
                .icon(day_mark(now))
                .padding(Sides::x(12.0))
                .child(
                    column()
                        .s(|s| s.gap(0))
                        .child(big_text(head, l.primary + 3.0, 700, ui::TEXT, 1.1))
                        .child(big_text(rest, l.secondary, 500, ui::MUTED, 1.15)),
                )
                .build()
        },
    )
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn day_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-day",
            name: "Dzień miesiąca",
            description: "Kartka z kalendarza z miesiącem i numerem dnia.",
            category: Category::Clock,
        },
        |ctx| clock_state(ctx, |_| ClockUnit::Day),
        |state, ctx, preview| {
            let now = state.value();
            let h = ui::tile::height();
            let band = (h * 0.3).round();
            // The weekday needs a 36 px page: on a shorter one it moves to the tooltip.
            let weekday = ctx.get("showWeekday") != Value::Bool(false) && h >= 34.0;
            let mut body = column()
                .s(|s| s.flex(1).align(Align::Center).justify(Justify::Center).gap(0))
                .child(big_text(
                    local_time(now).wDay.to_string(),
                    (h * if weekday { 0.4 } else { 0.48 }).round(),
                    700,
                    "#1c1c1f",
                    1.0,
                ));
            if weekday {
                body = body.child(big_text(
                    weekday_name(now, false),
                    (h * 0.17).round().max(8.0),
                    600,
                    "#6e6e73",
                    1.0,
                ));
            }
            tile(ctx, preview, clock_tip)
                .icon(day_mark(now))
                .width((h * 0.95).round())
                .padding(0.0)
                .gap(0)
                .background("#f5f5f7")
                .style(Style::new().column().align(Align::Stretch))
                .child(
                    row()
                        .s(|s| {
                            s.h(band as f32)
                                .bg(ui::DANGER)
                                .align(Align::Center)
                                .justify(Justify::Center)
                        })
                        .child(big_text(
                            month_name(now, false).to_uppercase(),
                            (band * 0.62).round().clamp(7.0, 13.0),
                            700,
                            "#fff",
                            1.0,
                        )),
                )
                .child(body)
                .build()
        },
    )
    .config(|| obj(json!({ "showWeekday": true })))
    .settings(vec![Setting::toggle("showWeekday", "Pokazuj dzień tygodnia")])
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn today_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-today",
            name: "Dziś",
            description: "Dzień tygodnia, data, godzina i aktualna pogoda.",
            category: Category::Clock,
        },
        |ctx| {
            ctx.hold(weather_poller());
            clock_state(ctx, |_| ClockUnit::Minute)
        },
        |state, ctx, preview| {
            let now = state.value();
            let l = ui::tile::lines();
            let tip = || {
                let w = weather();
                let mut lines = clock_tip();
                lines.push(if w.ready {
                    let city = if w.city.is_empty() {
                        String::new()
                    } else {
                        format!("{}: ", w.city)
                    };
                    format!("{city}{}° · {}", w.temperature, weather_label(w.code))
                } else {
                    String::new()
                });
                lines
            };
            let mut t = tile(ctx, preview, tip)
                .icon(day_mark(now))
                .padding(Sides::x(12.0))
                .gap(12)
                .child(
                    column()
                        .s(|s| s.gap(0))
                        .child(big_text(weekday_name(now, true), l.primary, 700, ui::TEXT, 1.15))
                        .child(caption(
                            // "26 listopada": the day with the month in the form Windows writes it after a day.
                            format_date_picture(now, "d MMMM"),
                            None,
                            None,
                        )),
                )
                .child(big_text(
                    time_text(now, &ctx.get_str("hourFormat"), false, false),
                    (ui::tile::height() * 0.4).round(),
                    700,
                    ui::TEXT,
                    1.0,
                ));
            if ctx.get("showWeather") != Value::Bool(false) && (weather().ready || preview) {
                t = t.child(
                    column()
                        .s(|s| s.gap(0).align(Align::End))
                        .child(big_text(temperature(preview), l.primary + 2.0, 700, ui::TEXT, 1.1))
                        .child(caption(conditions(preview), None, None)),
                );
            }
            t.build()
        },
    )
    .config(|| obj(json!({ "hourFormat": "system", "showWeather": true })))
    .settings(vec![
        hour_format_setting(),
        Setting::toggle("showWeather", "Pokazuj pogodę"),
    ])
    .menu(|_: &Store<f64>, _| clock_menu())
}

fn week_definition() -> Definition {
    define(
        Meta {
            kind: "clocks-week",
            name: "7 dni",
            description: "Tydzień w pasku, z wyróżnionym dzisiejszym dniem i aktualną temperaturą.",
            category: Category::Clock,
        },
        |ctx| {
            ctx.hold(weather_poller());
            clock_state(ctx, |_| ClockUnit::Day)
        },
        |state, ctx, preview| {
            let now = state.value();
            let today = local_time(now);
            let first = first_day_of_week();
            // Noon of each day, so a daylight-saving change never moves a day.
            let mut noon = today;
            (noon.wHour, noon.wMinute, noon.wSecond, noon.wMilliseconds) = (12, 0, 0, 0);
            let back = (today.wDayOfWeek as u32 + 7 - first) % 7;
            let start = from_local(&noon) - back as f64 * 86_400_000.0;
            let h = ui::tile::height();
            // Wide enough for "QUA"/"SÁB" on the highlighted day at every bar height.
            let cell = (h * 0.62).round().max(22.0) as f32;
            let l = ui::tile::lines();
            let days = (0..7).map(|i| {
                let ms = start + i as f64 * 86_400_000.0;
                let d = local_time(ms);
                let is_today = d.wDay == today.wDay && d.wMonth == today.wMonth;
                let short: String = weekday_name(ms, false)
                    .chars()
                    .take(3)
                    .collect::<String>()
                    .to_uppercase();
                view()
                    .s(|s| {
                        s.w(cell)
                            .h((h - if h < 34.0 { 4.0 } else { 8.0 }) as f32)
                            .radius(if h < 34.0 { 6 } else { 8 })
                            .bg(if is_today { ui::BLUE } else { "transparent" })
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .gap(1)
                    })
                    .child(big_text(
                        short,
                        8.0,
                        700,
                        if is_today { "#fff" } else { ui::MUTED },
                        1.0,
                    ))
                    .child(big_text(
                        d.wDay.to_string(),
                        l.primary,
                        700,
                        if is_today { "#fff" } else { ui::TEXT },
                        1.05,
                    ))
            });
            let mut t = tile(ctx, preview, clock_tip)
                .padding(Sides::x(6.0).right(8.0))
                .gap(2)
                .children(days);
            if ctx.get("showWeather") != Value::Bool(false) && (weather().ready || preview) {
                t = t.child(
                    column()
                        .s(|s| s.gap(0).align(Align::Center).padding(Sides::all(0.0).left(4.0)))
                        .child(big_text(temperature(preview), l.primary + 2.0, 700, ui::TEXT, 1.1))
                        .child(caption("dziś", None, None)),
                );
            }
            t.build()
        },
    )
    .config(|| obj(json!({ "showWeather": true })))
    .settings(vec![Setting::toggle("showWeather", "Pokazuj dzisiejszą temperaturę")])
    .menu(|_: &Store<f64>, _| clock_menu())
}

/// Every clock widget, in the gallery's order.
pub fn definitions() -> Vec<Definition> {
    vec![
        clock_definition(),
        flip_definition(),
        analog_definition(),
        segment_definition(),
        world_definition(),
        world_time_definition(),
        date_definition(),
        day_definition(),
        today_definition(),
        week_definition(),
    ]
}
