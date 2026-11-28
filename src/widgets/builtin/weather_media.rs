//! Port of `src/widgets/builtin/weather-media/` (shared, weather, media): the weather faces from
//! the Open-Meteo forecast and three small now-playing tiles.

use std::f64::consts::PI;

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::native::locale_format::{format_date_picture, format_time};
use crate::services::clock::local::local_time;
use crate::services::clock::{ClockUnit, every, now_ms, on_clock};
use crate::services::media::{
    media, media_position, next_track, open_player, play_pause, previous_track, source_name, use_media,
};
use crate::services::weather::weather_label;
use crate::services::weather_media_forecast::{
    DayForecast, Forecast, HourForecast, compass, forecast, forecast_poller, upcoming_days, upcoming_hours,
};
use crate::services::windows::launch;
use crate::theme::{device_px, ui};
use crate::ui::store::Store;
use crate::ui::svg::{LineCap, Svg, circle, path};
use crate::ui::{
    Align, Easing, El, Justify, Prop, Sides, StateStyle, Style, column, pct, pressable, row, svg, text, view,
};
use crate::util::js_to_fixed;
use crate::widgets::ui::{Tile, glyphs, round_button};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const H: f64 = 3_600_000.0;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn tip_id(ctx: &Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

// ---------------------------------------------------------------- shared

/// Demo data for the gallery preview while the forecast has not arrived.
fn demo() -> Forecast {
    let now = now_ms();
    let hour = (now / H).floor() * H;
    let mut t = local_time(now);
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = (0, 0, 0, 0);
    let t0 = crate::services::clock::local::from_local(&t);
    let codes = [1, 1, 2, 3, 61, 61, 2, 0];
    let rain = [5.0, 10.0, 20.0, 40.0, 70.0, 60.0, 20.0, 5.0];
    let hours = [24.0, 25.0, 26.0, 26.0, 25.0, 23.0, 22.0, 21.0]
        .into_iter()
        .enumerate()
        .map(|(i, temperature)| HourForecast {
            time: hour + i as f64 * H,
            temperature,
            code: codes[i],
            rain_chance: rain[i],
        })
        .collect();
    let days = [
        (2, 27.0, 18.0, 30.0),
        (61, 24.0, 17.0, 80.0),
        (3, 25.0, 16.0, 20.0),
        (0, 29.0, 17.0, 0.0),
        (1, 28.0, 18.0, 10.0),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (code, max, min, rain))| {
        let date = t0 + i as f64 * 24.0 * H;
        DayForecast {
            date,
            code,
            max,
            min,
            rain_chance: rain,
            rain_sum: if rain > 50.0 { 6.4 } else { 0.0 },
            sunrise: date + 6.1 * H,
            sunset: date + 17.9 * H,
        }
    })
    .collect();
    Forecast {
        ready: true,
        city: "Warszawa".into(),
        temperature: 24.0,
        feels_like: 25.0,
        code: 2,
        is_day: true,
        humidity: 62.0,
        wind: 12.0,
        wind_direction: 135.0,
        precipitation: 0.0,
        hours,
        days,
    }
}

/// The live forecast, or demo data in the gallery while it is still loading.
fn forecast_data(preview: bool) -> Forecast {
    let f = forecast();
    if f.ready || !preview { f } else { demo() }
}

/// "pon." → "Pon": Windows' abbreviated weekday in the user's language.
fn weekday(ms: f64) -> String {
    let day = format_date_picture(ms, "ddd");
    let day = day.trim_end_matches('.');
    let mut chars = day.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

const CLOUD_UP: &str = "M7 15h10.5a3.6 3.6 0 0 0 .5-7.17A5.2 5.2 0 0 0 8 6.3 4.4 4.4 0 0 0 7 15Z";
const CLOUD: &str = "M7 19h10.5a3.6 3.6 0 0 0 .5-7.17A5.2 5.2 0 0 0 8 10.3 4.4 4.4 0 0 0 7 19Z";

fn sun(s: Svg, cx: f64, cy: f64, r: f64) -> Svg {
    let rays: String = (0..8)
        .map(|i| {
            let a = i as f64 * PI / 4.0;
            let (x1, y1) = (cx + a.cos() * (r + 1.6), cy + a.sin() * (r + 1.6));
            let (x2, y2) = (cx + a.cos() * (r + 3.4), cy + a.sin() * (r + 3.4));
            format!(
                "M{} {}L{} {}",
                js_to_fixed(x1, 2),
                js_to_fixed(y1, 2),
                js_to_fixed(x2, 2),
                js_to_fixed(y2, 2)
            )
        })
        .collect();
    s.shape(circle(cx as f32, cy as f32, r as f32).fill("#ffcc33").stroke("none"))
        .shape(
            path(&rays)
                .fill("none")
                .stroke("#ffcc33")
                .stroke_width(1.6)
                .cap(LineCap::Round),
        )
}

fn moon(s: Svg, cx: f64, cy: f64, r: f64) -> Svg {
    let d = format!(
        "M{} {}a{r} {r} 0 1 0 {} {}A{} {} 0 0 1 {} {}Z",
        cx + r * 0.3,
        cy - r,
        r * 0.7,
        r * 1.55,
        r * 0.8,
        r * 0.8,
        cx + r * 0.3,
        cy - r
    );
    s.shape(path(&d).fill("#d6dcef").stroke("none"))
}

/// A small drawn icon for a WMO weather code, as the Windows weather widget shows beside the
/// temperature.
fn weather_icon(code: i32, is_day: bool, size: f32) -> El {
    let sky = |s: Svg, cx: f64, cy: f64, r: f64| if is_day { sun(s, cx, cy, r) } else { moon(s, cx, cy, r) };
    let s = Svg::new("0 0 24 24");
    let s = if code == 0 {
        sky(s, 12.0, 12.0, 5.0)
    } else if code <= 2 {
        sky(s, 9.0, 9.0, 4.0).shape(path(CLOUD).fill("#e6e8ee").stroke("none"))
    } else if code <= 48 {
        let s = s.shape(path(CLOUD).fill("#b8bcc6").stroke("none"));
        if code >= 45 {
            s.shape(
                path("M5 21.5h14")
                    .fill("none")
                    .stroke("#b8bcc6")
                    .stroke_width(1.4)
                    .cap(LineCap::Round),
            )
        } else {
            s
        }
    } else if code >= 95 {
        s.shape(path(CLOUD_UP).fill("#9ea3ae").stroke("none")).shape(
            path("M12.5 15l-2.5 4h3l-1.5 4 4-5.5h-3l1.5-2.5Z")
                .fill("#ffcc33")
                .stroke("none"),
        )
    } else {
        let snow = (71..=77).contains(&code) || code == 85 || code == 86;
        let s = s.shape(path(CLOUD_UP).fill("#c9ccd4").stroke("none"));
        if snow {
            s.shape(circle(8.5, 19.0, 1.2).fill("#fff").stroke("none"))
                .shape(circle(12.5, 21.0, 1.2).fill("#fff").stroke("none"))
                .shape(circle(16.5, 19.0, 1.2).fill("#fff").stroke("none"))
        } else {
            s.shape(
                path("M9 17l-1 3M13 17l-1 3M17 17l-1 3")
                    .fill("none")
                    .stroke("#4aa8ff")
                    .stroke_width(1.6)
                    .cap(LineCap::Round),
            )
        }
    };
    svg(s, size, size)
}

/// The unit choice every weather tile offers; Open-Meteo answers in °C and km/h, converted here.
fn unit_setting() -> Setting {
    Setting::choice(
        "unit",
        "Jednostka",
        &[("c", "Celsjusz (°C, km/h)"), ("f", "Fahrenheit (°F, mph)")],
    )
}

fn fahrenheit(ctx: &Ctx) -> bool {
    ctx.get_str("unit") == "f"
}

/// A temperature (°C from the service) in the tile's unit, rounded.
fn temp(celsius: f64, f: bool) -> i64 {
    crate::util::js_round(if f { celsius * 9.0 / 5.0 + 32.0 } else { celsius }) as i64
}

/// "12 km/h" or "7 mph".
fn wind_speed(kmh: f64, f: bool) -> String {
    if f {
        format!("{} mph", crate::util::js_round(kmh / 1.609))
    } else {
        format!("{} km/h", crate::util::js_round(kmh))
    }
}

const SLOT: f64 = 15.0 * 60_000.0;

/// The weather tiles' tooltip: what the numbers are and where they come from. Open-Meteo's
/// current values are 15-minute averages; the service refetches at the end of each slot, so the
/// values shown are those of the slot that started at `slot`.
fn weather_tip(f: &Forecast, unit: bool, extra: Vec<String>) -> Vec<String> {
    if !f.ready {
        return vec!["Pogoda: wczytywanie…".into(), "Źródło: Open-Meteo".into()];
    }
    let slot = (now_ms() / SLOT).floor() * SLOT;
    let city = if f.city.is_empty() {
        String::new()
    } else {
        format!("{}: ", f.city)
    };
    let mut tip = vec![
        format!("{city}{}° · {}", temp(f.temperature, unit), weather_label(f.code)),
        format!(
            "Odczuwalna {}° · wilgotność {}% · wiatr {}",
            temp(f.feels_like, unit),
            f.humidity,
            wind_speed(f.wind, unit)
        ),
    ];
    tip.extend(extra);
    tip.push(format!(
        "Open-Meteo, lokalizacja z adresu IP · dane z {} (co 15 min)",
        format_time(slot, false, false)
    ));
    tip.push("Kliknij, aby otworzyć aplikację Pogoda".into());
    tip
}

// ---------------------------------------------------------------- weather

/// The Windows weather app (MSN Weather), which the taskbar's weather opens.
fn open_weather() {
    launch("msnweather:");
}

/// `now` moves on the shared clock at the coarsest boundary the face shows (none when it shows
/// no time); the forecast is held while the widget is placed.
fn weather_setup(ctx: &Ctx, unit: Option<ClockUnit>) -> Store<f64> {
    ctx.hold(forecast_poller());
    let state = Store::new(now_ms());
    if let Some(unit) = unit {
        let s = state.clone();
        let sub = on_clock(every(unit), move |now| s.set(now));
        ctx.on_dispose(move || sub.cancel());
    }
    state
}

fn weather_menu() -> Vec<Vec<MenuItem>> {
    vec![vec![MenuItem::new("Otwórz Pogodę", open_weather).icon("\u{E8A7}")]]
}

/// Small figures (numbers aligned, one line ending in an ellipsis).
fn small(content: impl Into<String>, color: Option<&str>, size: Option<f32>, weight: Option<u16>) -> El {
    let color = color.unwrap_or(ui::MUTED).to_string();
    text(content).s(move |s| {
        s.font_size(size.unwrap_or(10.0))
            .weight(weight.unwrap_or(500))
            .fg(color.as_str())
            .tabular()
            .nowrap()
            .clip()
            .ellipsis()
            .line_height(1.15)
    })
}

fn deg(n: Option<f64>, f: bool) -> String {
    n.map_or_else(|| "–".into(), |n| format!("{}°", temp(n, f)))
}

/// The tile every weather face sits on: opens the weather app, tip off in the gallery.
fn weather_tile(ctx: &Ctx, preview: bool, tip: impl Fn() -> Vec<String> + 'static) -> Tile {
    let tile = Tile::new().preview(preview).tip(&tip_id(ctx), tip);
    if preview { tile } else { tile.on_click(open_weather) }
}

fn weather_now() -> Definition {
    define(
        Meta {
            kind: "weather-media-weather",
            name: "Pogoda",
            description: "Temperatura teraz oraz dzisiejsza najwyższa i najniższa.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, Some(ClockUnit::Day)),
        |state: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let u = fahrenheit(ctx);
            let today = upcoming_days(1, state.value())
                .into_iter()
                .next()
                .or_else(|| f.days.first().cloned());
            let icon = (ui::tile::control() * 0.9).round() as f32;
            let lines = ui::tile::lines();
            let tip_today = today.clone();
            let tip_f = f.clone();
            weather_tile(ctx, preview, move || {
                let extra = tip_today
                    .as_ref()
                    .map(|d| vec![format!("Dziś: maks. {}° · min. {}°", temp(d.max, u), temp(d.min, u))])
                    .unwrap_or_default();
                weather_tip(&tip_f, u, extra)
            })
            .padding(Sides::x(8.0).right(12.0))
            .gap(6)
            .child(weather_icon(f.code, f.is_day, icon))
            .child(
                column()
                    .s(|s| s.gap(0).min_w(0).justify(Justify::Center))
                    .child(
                        text(if f.ready {
                            format!("{}°", temp(f.temperature, u))
                        } else {
                            "–".into()
                        })
                        .s(|s| {
                            s.font_size(lines.primary + 3.0)
                                .weight(700)
                                .fg(ui::TEXT)
                                .tabular()
                                .line_height(1.1)
                        }),
                    )
                    .child(small(
                        today.map_or_else(
                            || "Wczytywanie".to_string(),
                            |d| format!("↑{}° ↓{}°", temp(d.max, u), temp(d.min, u)),
                        ),
                        None,
                        None,
                        None,
                    )),
            )
            .build()
        },
    )
    .config(|| obj(json!({ "unit": "c" })))
    .settings(vec![unit_setting()])
    .menu(|_: &Store<f64>, _| weather_menu())
}

fn weather_details() -> Definition {
    define(
        Meta {
            kind: "weather-media-details",
            name: "Szczegóły pogody",
            description: "Wiatr, szansa na deszcz i rozpiętość temperatury w ciągu dnia.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, Some(ClockUnit::Day)),
        |state: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let u = fahrenheit(ctx);
            let today = upcoming_days(1, state.value())
                .into_iter()
                .next()
                .or_else(|| f.days.first().cloned());
            let cell = |label: &str, value: String| {
                column()
                    .s(|s| s.gap(1).min_w(0).justify(Justify::Center))
                    .child(small(label, None, Some(9.0), None))
                    .child(small(value, Some(ui::TEXT), Some(11.0), Some(650)))
            };
            let (tip_f, tip_today) = (f.clone(), today.clone());
            let wind = if f.ready {
                let speed = if u {
                    crate::util::js_round(f.wind / 1.609)
                } else {
                    f.wind
                };
                format!("{speed} {}", compass(f.wind_direction))
            } else {
                "–".into()
            };
            weather_tile(ctx, preview, move || {
                let mut extra = Vec::new();
                if tip_f.ready {
                    extra.push(format!(
                        "Wiatr {} {}",
                        compass(tip_f.wind_direction),
                        wind_speed(tip_f.wind, u)
                    ));
                }
                if let Some(d) = &tip_today {
                    let sum = if d.rain_sum != 0.0 {
                        format!(" ({} mm)", js_to_fixed(d.rain_sum, 1).replace('.', ","))
                    } else {
                        String::new()
                    };
                    extra.push(format!("Szansa na deszcz dziś: {}%{sum}", d.rain_chance));
                }
                weather_tip(&tip_f, u, extra)
            })
            .padding(Sides::x(10.0).right(12.0))
            .gap(12)
            .child(cell("Wiatr", wind))
            .child(cell(
                "Deszcz",
                today
                    .as_ref()
                    .map_or_else(|| "–".into(), |d| format!("{}%", d.rain_chance)),
            ))
            .child(cell(
                "Dzień",
                today
                    .as_ref()
                    .map_or_else(|| "–".into(), |d| format!("{}–{}°", temp(d.min, u), temp(d.max, u))),
            ))
            .build()
        },
    )
    .config(|| obj(json!({ "unit": "c" })))
    .settings(vec![unit_setting()])
    .menu(|_: &Store<f64>, _| weather_menu())
}

fn weather_forecast() -> Definition {
    define(
        Meta {
            kind: "weather-media-forecast",
            name: "Dziś i prognoza",
            description: "Dziś i kolejne 3 dni, z najwyższą i najniższą temperaturą.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, Some(ClockUnit::Day)),
        |state: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let u = fahrenheit(ctx);
            let n = (ctx.get_f64("days", 4.0) as usize).clamp(3, 5);
            let mut list = upcoming_days(n, state.value());
            if list.is_empty() {
                list = f.days.iter().take(n).cloned().collect();
            }
            let day_name = |i: usize, d: &DayForecast| if i == 0 { "Dziś".to_string() } else { weekday(d.date) };
            let (tip_f, tip_list) = (f.clone(), list.clone());
            let mut tile = weather_tile(ctx, preview, move || {
                let extra = tip_list
                    .iter()
                    .enumerate()
                    .map(|(i, d)| {
                        format!(
                            "{}: {}, {}°/{}°, deszcz {}%",
                            day_name(i, d),
                            weather_label(d.code),
                            temp(d.max, u),
                            temp(d.min, u),
                            d.rain_chance
                        )
                    })
                    .collect();
                weather_tip(&tip_f, u, extra)
            })
            .gap(4)
            .padding(Sides::x(8.0));
            if list.is_empty() {
                tile = tile.child(small("Wczytywanie prognozy…", None, None, None));
            }
            // Fixed cells: the min temperature of one day no longer runs into the next day's icon.
            for (i, d) in list.iter().enumerate() {
                tile = tile.child(
                    column()
                        .s(|s| s.w(44).align(Align::Center).gap(1).justify(Justify::Center))
                        .child(small(
                            day_name(i, d),
                            Some(if i == 0 { ui::TEXT } else { ui::MUTED }),
                            Some(9.0),
                            Some(if i == 0 { 700 } else { 500 }),
                        ))
                        .child(
                            row()
                                .s(|s| s.align(Align::Center).gap(2))
                                .child(weather_icon(d.code, true, 13.0))
                                .child(small(
                                    format!("{}°", temp(d.max, u)),
                                    Some(ui::TEXT),
                                    Some(10.0),
                                    Some(650),
                                ))
                                .child(small(format!("{}°", temp(d.min, u)), None, Some(9.0), None)),
                        ),
                );
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "unit": "c", "days": "4" })))
    .settings(vec![
        unit_setting(),
        Setting::choice(
            "days",
            "Dni",
            &[("3", "Dziś i 2 dni"), ("4", "Dziś i 3 dni"), ("5", "Dziś i 4 dni")],
        ),
    ])
    .menu(|_: &Store<f64>, _| weather_menu())
}

fn weather_status() -> Definition {
    define(
        Meta {
            kind: "weather-media-status",
            name: "Warunki pogodowe",
            description: "Pogoda teraz w słowach i Twoje miasto.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, None),
        |_: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let lines = ui::tile::lines();
            let u = fahrenheit(ctx);
            let tip_f = f.clone();
            let first = if f.ready {
                let t = if ctx.get_bool("showTemperature") {
                    format!("{}° · ", temp(f.temperature, u))
                } else {
                    String::new()
                };
                format!("{t}{}", weather_label(f.code))
            } else {
                "Wczytywanie…".into()
            };
            let line = |s: Style| s.nowrap().clip().ellipsis().line_height(lines.line_height);
            weather_tile(ctx, preview, move || weather_tip(&tip_f, u, Vec::new()))
                .gap(7)
                .padding(Sides::x(8.0).right(12.0))
                .style(Style::new().max_w(220))
                .child(weather_icon(
                    f.code,
                    f.is_day,
                    (ui::tile::control() * 0.85).round() as f32,
                ))
                .child(
                    column()
                        .s(|s| s.flex(1).gap(lines.gap).min_w(0).justify(Justify::Center))
                        .child(text(first).s(|s| line(s.font_size(lines.primary - 1.0).weight(650).fg(ui::TEXT))))
                        .child(
                            text(if f.city.is_empty() {
                                "Ustalanie lokalizacji".into()
                            } else {
                                f.city.clone()
                            })
                            .s(|s| line(s.font_size(lines.secondary - 1.0).fg(ui::MUTED))),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "showTemperature": true, "unit": "c" })))
    .settings(vec![
        Setting::toggle("showTemperature", "Pokazuj temperaturę"),
        unit_setting(),
    ])
    .menu(|_: &Store<f64>, _| weather_menu())
}

fn weather_hourly() -> Definition {
    define(
        Meta {
            kind: "weather-media-hourly",
            name: "Prognoza godzinowa",
            description: "Temperatura i pogoda w najbliższych 6 godzinach.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, Some(ClockUnit::Hour)),
        |state: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let u = fahrenheit(ctx);
            let rain = ctx.get_bool("showRain");
            let mut hours = upcoming_hours(6, state.value());
            if hours.is_empty() {
                hours = f.hours.iter().take(6).cloned().collect();
            }
            let (tip_f, tip_hours) = (f.clone(), hours.clone());
            let mut tile = weather_tile(ctx, preview, move || {
                let extra = tip_hours
                    .iter()
                    .map(|h| {
                        format!(
                            "{}: {} · {} · deszcz {}%",
                            format_time(h.time, false, false),
                            deg(Some(h.temperature), u),
                            weather_label(h.code),
                            h.rain_chance
                        )
                    })
                    .collect();
                weather_tip(&tip_f, u, extra)
            })
            .gap(2)
            .padding(Sides::x(8.0));
            if hours.is_empty() {
                tile = tile.child(small("Wczytywanie prognozy…", None, None, None));
            }
            for (i, h) in hours.iter().enumerate() {
                let label = if i == 0 {
                    "Teraz".to_string()
                } else {
                    format!("{}:00", local_time(h.time).wHour)
                };
                tile = tile.child(
                    column()
                        .s(|s| s.w(34).align(Align::Center).gap(1).justify(Justify::Center))
                        .child(small(
                            label,
                            Some(if i == 0 { ui::TEXT } else { ui::MUTED }),
                            Some(9.0),
                            Some(if i == 0 { 700 } else { 500 }),
                        ))
                        .child(
                            row()
                                .s(|s| s.align(Align::Center).gap(2))
                                .child(weather_icon(h.code, true, 12.0))
                                .child(small(
                                    if rain {
                                        format!("{}%", h.rain_chance)
                                    } else {
                                        deg(Some(h.temperature), u)
                                    },
                                    Some(if rain { "#4aa8ff" } else { ui::TEXT }),
                                    Some(10.0),
                                    Some(650),
                                )),
                        ),
                );
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "showRain": false, "unit": "c" })))
    .settings(vec![
        Setting::toggle("showRain", "Pokazuj szansę na deszcz").describe("Zamiast temperatury."),
        unit_setting(),
    ])
    .menu(|_: &Store<f64>, _| weather_menu())
}

fn weather_sun() -> Definition {
    define(
        Meta {
            kind: "weather-media-sun",
            name: "Wschód i zachód słońca",
            description: "Położenie słońca na niebie między wschodem a zachodem.",
            category: Category::Clock,
        },
        |ctx| weather_setup(ctx, Some(ClockUnit::Minute)),
        |state: &Store<f64>, ctx, preview| {
            let f = forecast_data(preview);
            let now = state.value();
            let today = upcoming_days(1, now)
                .into_iter()
                .next()
                .or_else(|| f.days.first().cloned());
            let w = 56.0f64;
            let h = (ui::tile::height() - 16.0).clamp(18.0, 26.0);
            let r = (w / 2.0 - 4.0).min(h - 4.0);
            let (cx, cy) = (w / 2.0, h - 2.0);
            let mut sun_at = None;
            let mut progress = 0.0;
            if let Some(d) = &today {
                progress = (now - d.sunrise) / (d.sunset - d.sunrise);
                if (0.0..=1.0).contains(&progress) {
                    let a = PI * (1.0 - progress);
                    sun_at = Some((cx + a.cos() * r, cy - a.sin() * r));
                }
            }
            let arc = format!("M{} {cy}A{r} {r} 0 0 1 {} {cy}", cx - r, cx + r);
            let t = progress.clamp(0.0, 1.0);
            let end = (cx + (PI * (1.0 - t)).cos() * r, cy - (PI * (1.0 - t)).sin() * r);
            let mut shape = Svg::with_box([0.0, 0.0, w as f32, h as f32])
                .shape(
                    path(&format!("M1 {cy}H{}", w - 1.0))
                        .fill("none")
                        .stroke(ui::FAINT)
                        .stroke_width(1.0),
                )
                .shape(
                    path(&arc)
                        .fill("none")
                        .stroke(ui::TRACK)
                        .stroke_width(1.6)
                        .dash("2 2.5"),
                );
            if t > 0.0 {
                let done = format!(
                    "M{} {cy}A{r} {r} 0 0 1 {} {}",
                    cx - r,
                    js_to_fixed(end.0, 2),
                    js_to_fixed(end.1, 2)
                );
                shape = shape.shape(
                    path(&done)
                        .fill("none")
                        .stroke("#ffb340")
                        .stroke_width(1.8)
                        .cap(LineCap::Round),
                );
            }
            if let Some((x, y)) = sun_at {
                shape = shape.shape(circle(x as f32, y as f32, 3.6).fill("#ffcc33").stroke("none"));
            }
            let u = fahrenheit(ctx);
            let (tip_f, tip_today) = (f.clone(), today.clone());
            weather_tile(ctx, preview, move || {
                let extra = tip_today
                    .as_ref()
                    .map(|d| {
                        vec![
                            format!(
                                "Wschód słońca {} · zachód słońca {}",
                                format_time(d.sunrise, false, false),
                                format_time(d.sunset, false, false)
                            ),
                            format!(
                                "Minęło {}% dnia (od wschodu do zachodu)",
                                crate::util::js_round(progress.clamp(0.0, 1.0) * 100.0)
                            ),
                        ]
                    })
                    .unwrap_or_default();
                weather_tip(&tip_f, u, extra)
            })
            .gap(8)
            .padding(Sides::x(10.0).right(12.0))
            .child(svg(shape, w as f32, h as f32))
            .child(
                column()
                    .s(|s| s.gap(1).min_w(0).justify(Justify::Center))
                    .child(small(
                        today
                            .as_ref()
                            .map_or_else(|| "–".into(), |d| format!("↑ {}", format_time(d.sunrise, false, false))),
                        Some(ui::TEXT),
                        Some(10.0),
                        Some(600),
                    ))
                    .child(small(
                        today.as_ref().map_or_else(
                            || "Wczytywanie".into(),
                            |d| format!("↓ {}", format_time(d.sunset, false, false)),
                        ),
                        None,
                        Some(10.0),
                        None,
                    )),
            )
            .build()
        },
    )
    .config(|| obj(json!({ "unit": "c" })))
    .menu(|_: &Store<f64>, _| weather_menu())
}

// ---------------------------------------------------------------- media

/// What the tiles draw: the Windows media session, or a demo track in the gallery when nothing plays.
struct Track {
    active: bool,
    title: String,
    artist: String,
    playing: bool,
    progress: f64,
    position: f64,
    duration: f64,
}

fn track(preview: bool) -> Track {
    let m = media();
    let active = m.active && !m.title.is_empty();
    if preview && !active {
        return Track {
            active: true,
            title: "Blinding Lights".into(),
            artist: "The Weeknd".into(),
            playing: true,
            progress: 0.42,
            position: 84.0,
            duration: 200.0,
        };
    }
    // Read at render: the media clock (each whole second while playing) re-renders with a new position.
    let position = media_position();
    let second = if !m.artist.is_empty() {
        m.artist.clone()
    } else if !m.app.is_empty() {
        source_name(&m.app)
    } else {
        String::new()
    };
    Track {
        active,
        title: if active { m.title.clone() } else { "Nic nie gra".into() },
        artist: if active { second } else { "Otwórz odtwarzacz".into() },
        playing: m.playing,
        progress: if m.duration > 0.0 { position / m.duration } else { 0.0 },
        position,
        duration: m.duration,
    }
}

fn media_defaults() -> Map<String, Value> {
    obj(json!({ "hideWhenIdle": true }))
}

fn idle_setting() -> Setting {
    Setting::toggle("hideWhenIdle", "Ukryj, gdy nic nie gra")
        .describe("Znika z docka, dopóki żaden odtwarzacz nie ma otwartych multimediów.")
}

fn media_hidden(ctx: &Ctx) -> bool {
    let m = media();
    ctx.get_bool("hideWhenIdle") && !(m.active && !m.title.is_empty())
}

fn media_menu() -> Vec<Vec<MenuItem>> {
    let m = media();
    let mut sections = vec![vec![
        MenuItem::new(if m.playing { "Wstrzymaj" } else { "Odtwarzaj" }, play_pause).icon(if m.playing {
            "pause"
        } else {
            "play"
        }),
        MenuItem::new("Następny", next_track).icon("skip-forward"),
        MenuItem::new("Poprzedni", previous_track).icon("skip-back"),
    ]];
    if !m.app.is_empty() {
        sections.push(vec![
            MenuItem::new(&format!("Otwórz {}", source_name(&m.app)), || open_player(None)).icon("\u{E8A7}"),
        ]);
    }
    sections
}

/// "3:07"
fn media_clock(seconds: f64) -> String {
    let s = seconds.floor().max(0.0) as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Fades on hover and opens the player on click (the title of a media tile).
fn open_press(child: El, flex: bool) -> El {
    pressable()
        .on_click(|| open_player(None))
        .s(|s| {
            let s = s
                .min_w(0)
                .cursor(crate::ui::Cursor::Pointer)
                .opacity(1)
                .hover(StateStyle::new().opacity(0.75))
                .transition(Prop::Opacity, 120.0, Easing::EaseOut);
            if flex { s.flex(1) } else { s }
        })
        .child(child)
}

fn track_text(title: &str, artist: &str, open: bool) -> El {
    let lines = ui::tile::lines();
    let line = move |s: Style| s.nowrap().clip().ellipsis().line_height(lines.line_height);
    // Wrapped, the press box grows along the row; the column inside keeps its content height
    // (`flex: 1` there would grow it along the press box's column from a zero basis).
    let body = column()
        .s(|s| {
            let s = s.gap(lines.gap).min_w(0);
            if open { s } else { s.flex(1) }
        })
        .child(text(title.to_string()).s(|s| line(s.font_size(lines.primary - 1.0).weight(650).fg(ui::TEXT))))
        .child(text(artist.to_string()).s(|s| line(s.font_size(lines.secondary - 1.0).fg(ui::MUTED))));
    if open { open_press(body, true) } else { body }
}

fn play_button(playing: bool) -> El {
    round_button(
        None,
        Some(ui::BLUE),
        play_pause,
        if playing {
            glyphs::pause(14.0, "#fff")
        } else {
            glyphs::play(14.0, "#fff")
        },
    )
}

/// Side padding equal to the space above and below the controls.
fn control_inset() -> f32 {
    ((ui::tile::height() - ui::tile::control()) / 2.0) as f32
}

fn now_compact() -> Definition {
    define(
        Meta {
            kind: "weather-media-now-compact",
            name: "Teraz odtwarzane (kompaktowy)",
            description: "Tytuł, wykonawca i przycisk odtwarzania/pauzy.",
            category: Category::Media,
        },
        |ctx| ctx.hold(use_media()),
        |_, _, preview| {
            let t = track(preview);
            Tile::new()
                .icon(play_button(t.playing))
                .width(176)
                .padding(Sides::x(10.0).right(control_inset()))
                .preview(preview)
                .child(track_text(&t.title, &t.artist, t.active && !preview))
                .child(play_button(t.playing))
                .build()
        },
    )
    .config(media_defaults)
    .settings(vec![idle_setting()])
    .hidden(|_: &(), ctx| media_hidden(ctx))
    .menu(|_: &(), _| media_menu())
}

/// A ring from 12 o'clock clockwise, `p` of the way round.
fn ring_path(cx: f64, cy: f64, r: f64, p: f64) -> String {
    let a = p.clamp(0.0, 0.9999) * PI * 2.0;
    let x = cx + a.sin() * r;
    let y = cy - a.cos() * r;
    format!(
        "M{cx} {}A{r} {r} 0 {} 1 {} {}",
        cy - r,
        if a > PI { 1 } else { 0 },
        js_to_fixed(x, 2),
        js_to_fixed(y, 2)
    )
}

fn now_mini() -> Definition {
    define(
        Meta {
            kind: "weather-media-now-mini",
            name: "Teraz odtwarzane (mini)",
            description: "Okrągły przycisk odtwarzania/pauzy z postępem utworu dookoła.",
            category: Category::Media,
        },
        |ctx| ctx.hold(use_media()),
        |_, ctx, preview| {
            let t = track(preview);
            let size = ui::tile::height() as f32;
            let ring = device_px((ui::tile::height() - 6.0).min(34.0), true) as f32;
            let stroke = 2.4f32;
            let r = ring / 2.0 - stroke / 2.0;
            let mut shape = Svg::with_box([0.0, 0.0, ring, ring]).shape(
                circle(ring / 2.0, ring / 2.0, r)
                    .fill("none")
                    .stroke(ui::TRACK)
                    .stroke_width(stroke),
            );
            if t.progress > 0.0 {
                shape = shape.shape(
                    path(&ring_path(
                        (ring / 2.0) as f64,
                        (ring / 2.0) as f64,
                        r as f64,
                        t.progress,
                    ))
                    .fill("none")
                    .stroke(ui::BLUE)
                    .stroke_width(stroke)
                    .cap(LineCap::Round),
                );
            }
            let glyph = (ring * 0.4).round();
            let (title, artist, active) = (t.title.clone(), t.artist.clone(), t.active);
            let mut tile = Tile::new()
                .width(size)
                .padding(Sides::all(0.0))
                .style(Style::new().justify(Justify::Center))
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    if active {
                        vec![title.clone(), artist.clone()]
                    } else {
                        vec!["Nic nie gra".into()]
                    }
                })
                .child(
                    view()
                        .s(|s| s.w(ring).h(ring).align(Align::Center).justify(Justify::Center))
                        .child(view().s(|s| s.absolute().left(0).top(0)).child(svg(shape, ring, ring)))
                        .child(if t.playing {
                            glyphs::pause(glyph, "#fff")
                        } else {
                            glyphs::play(glyph, "#fff")
                        }),
                );
            if !preview {
                tile = tile.on_click(play_pause);
            }
            tile.build()
        },
    )
    .config(media_defaults)
    .settings(vec![idle_setting()])
    .hidden(|_: &(), ctx| media_hidden(ctx))
    .menu(|_: &(), _| media_menu())
}

fn now_bar() -> Definition {
    define(
        Meta {
            kind: "weather-media-now-bar",
            name: "Teraz odtwarzane (pasek)",
            description: "Utwór z paskiem postępu, czasem i przyciskami odtwarzania i przewijania.",
            category: Category::Media,
        },
        |ctx| ctx.hold(use_media()),
        |_, ctx, preview| {
            let t = track(preview);
            let lines = ui::tile::lines();
            let bar = device_px(3.0, false) as f32;
            let show_time = ctx.get_bool("showTime") && t.duration > 0.0;
            let title = if t.active && !t.artist.is_empty() {
                format!("{} — {}", t.title, t.artist)
            } else {
                t.title.clone()
            };
            let title = text(title).s(|s| {
                s.font_size(lines.primary - 1.0)
                    .weight(650)
                    .fg(ui::TEXT)
                    .nowrap()
                    .clip()
                    .ellipsis()
                    .line_height(lines.line_height)
            });
            let time = |seconds: f64| text(media_clock(seconds)).s(|s| s.font_size(9).fg(ui::MUTED).tabular());
            let mut track_row = row().s(|s| s.align(Align::Center).gap(6));
            if show_time {
                track_row = track_row.child(time(t.position));
            }
            let fill = (t.progress * 1000.0).round() as f32 / 10.0;
            track_row = track_row.child(
                view()
                    .s(|s| s.flex(1).h(bar).radius(bar / 2.0).bg(ui::TRACK).clip())
                    .child(view().s(|s| {
                        s.w(pct(fill)).h(bar).radius(bar / 2.0).bg(ui::BLUE).transition(
                            Prop::Width,
                            900.0,
                            Easing::Linear,
                        )
                    })),
            );
            if show_time {
                track_row = track_row.child(time(t.duration));
            }
            let open = t.active && !preview;
            Tile::new()
                .icon(play_button(t.playing))
                .width(250)
                .padding(Sides::x(10.0).right(control_inset()))
                .gap(6)
                .preview(preview)
                .child(
                    column()
                        .s(|s| s.flex(1).gap(4).min_w(0))
                        .child(if open { open_press(title, false) } else { title })
                        .child(track_row),
                )
                .child(
                    row()
                        .s(|s| s.gap(5).align(Align::Center))
                        .child(play_button(t.playing))
                        .child(round_button(None, None, next_track, glyphs::next(13.0, "#fff"))),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "hideWhenIdle": true, "showTime": true })))
    .settings(vec![
        idle_setting(),
        Setting::toggle("showTime", "Pokazuj czas").describe("Czas odtwarzania i długość obok paska."),
    ])
    .hidden(|_: &(), ctx| media_hidden(ctx))
    .menu(|_: &(), _| media_menu())
}

/// The weather-media widgets, in the original's order (`weather-media/index.ts`).
pub fn definitions() -> Vec<Definition> {
    vec![
        weather_now(),
        weather_details(),
        weather_forecast(),
        weather_status(),
        weather_hourly(),
        weather_sun(),
        now_compact(),
        now_mini(),
        now_bar(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_and_paths() {
        assert_eq!(temp(21.4, false), 21);
        assert_eq!(temp(20.0, true), 68);
        assert_eq!(wind_speed(16.09, true), "10 mph");
        assert_eq!(wind_speed(12.4, false), "12 km/h");
        assert_eq!(media_clock(187.9), "3:07");
        assert_eq!(ring_path(10.0, 10.0, 8.0, 0.5), "M10 2A8 8 0 0 1 10.00 18.00");
        assert_eq!(deg(None, false), "–");
        let d = demo();
        assert!(d.ready && d.hours.len() == 8 && d.days.len() == 5);
    }
}
