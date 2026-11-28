//! Port of `src/widgets/builtin/clock-weather.tsx`: the time, the day and the temperature in one
//! block. Port of `src/services/clock-tooltip.ts` too (its additional clocks come with
//! native/clocks.ts).

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::native::desktop::open_notification_center;
use crate::native::locale_format::{format_date_picture, format_time};
use crate::native::shell::launch;
use crate::services::clock::{ClockUnit, every, local::local_time, now_ms, on_clock};
use crate::services::weather::{weather, weather_label, weather_poller};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, Justify, Sides, column, row, text, view};
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Definition, Meta, Setting, define};

/// "seg." → "Seg": Windows' abbreviated weekday, capitalised for the label.
fn weekday(ms: f64) -> String {
    let day = format_date_picture(ms, "ddd");
    let day = day.trim_end_matches('.');
    let mut c = day.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

pub use crate::services::clock_tooltip::clock_tip;

fn default_config() -> Map<String, Value> {
    json!({ "showWeather": true }).as_object().cloned().unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "clock-weather",
            name: "Zegar i pogoda",
            description: "Godzina, dzień i temperatura w jednym bloku.",
            category: Category::Clock,
        },
        |ctx| {
            let state = Store::new(now_ms());
            // Moves on the minute boundary (the shared clock), so the time never lags a full minute.
            let s = state.clone();
            let sub = on_clock(every(ClockUnit::Minute), move |now| s.set(now));
            ctx.on_dispose(move || sub.cancel());
            ctx.hold(weather_poller());
            state
        },
        |state, ctx, preview| {
            let now = state.value();
            let w = weather();
            let tile_h = ui::tile::height();
            let compact = tile_h < 44.0;
            let head = if compact { 15.0 } else { 25.0 };
            // Below the red band: the circle only where it fits whole, else plain text.
            let room = tile_h - head;
            let badge = if compact { 16.0 } else { 22.0 };
            let circle = room >= badge + 3.0;
            let temp = if w.ready {
                format!("{}°", w.temperature)
            } else {
                "–".into()
            };
            let show = ctx.get_bool("showWeather");
            let mut bottom = row().s(|s| {
                s.flex(1)
                    .align(Align::Center)
                    .justify(Justify::Between)
                    .padding(Sides::x(0.0).left(6.0).right(5.0))
            });
            bottom = if compact {
                // The Windows-height bar has room for one line: "Ter 17".
                bottom.child(
                    text(format!("{} {}", weekday(now), local_time(now).wDay))
                        .s(|s| s.font_size(10).weight(700).fg("#fff").tabular().line_height(1.0)),
                )
            } else {
                bottom.child(
                    column()
                        .s(|s| s.gap(0))
                        .child(text(weekday(now)).s(|s| s.font_size(9).weight(600).fg(ui::MUTED)))
                        .child(
                            text(local_time(now).wDay.to_string())
                                .s(|s| s.font_size(12).weight(700).fg("#fff").tabular().line_height(1.0)),
                        ),
                )
            };
            if show {
                bottom = bottom.child(if circle {
                    view()
                        .s(|s| {
                            s.w(badge)
                                .h(badge)
                                .radius(badge / 2.0)
                                .bg("#d8d8dc")
                                .align(Align::Center)
                                .justify(Justify::Center)
                        })
                        .child(text(temp.clone()).s(|s| {
                            s.font_size(if compact { 8 } else { 9 })
                                .weight(700)
                                .fg("#111")
                                .tabular()
                                .line_height(1.0)
                        }))
                } else {
                    text(temp.clone()).s(|s| s.font_size(10).weight(700).fg("#d8d8dc").tabular().line_height(1.0))
                });
            }
            // A clock: a click opens the calendar and notifications, as the taskbar clock does.
            Tile::new()
                .width(66)
                .background("#000")
                .padding(0)
                .gap(0)
                .on_click(open_notification_center)
                .preview(preview)
                .tip(&format!("tip:{}", ctx.instance_id()), || {
                    let w = weather();
                    let mut lines = clock_tip();
                    lines.push(if w.ready {
                        format!(
                            "{}{}° · {}",
                            if w.city.is_empty() {
                                String::new()
                            } else {
                                format!("{}: ", w.city)
                            },
                            w.temperature,
                            weather_label(w.code)
                        )
                    } else {
                        String::new()
                    });
                    lines
                })
                .style(crate::ui::Style::new().column().align(Align::Stretch))
                .child(
                    row()
                        .s(|s| s.h(head).bg(ui::RED).align(Align::Center).justify(Justify::Center))
                        .child(text(format_time(now, false, false)).s(|s| {
                            s.font_size(if compact { 12 } else { 16 })
                                .weight(700)
                                .fg("#fff")
                                .tabular()
                        })),
                )
                .child(bottom)
                .build()
        },
    )
    .config(default_config)
    .settings(vec![
        Setting::toggle("showWeather", "Pokazuj temperaturę").describe("Kółko z aktualną temperaturą."),
    ])
    .menu(|_: &Store<f64>, _| {
        vec![vec![
            MenuItem::new("Otwórz Zegar Windows", || launch("ms-clock:")).icon("bell"),
            MenuItem::new("Dostosuj datę i godzinę", || launch("ms-settings:dateandtime")).icon("settings"),
        ]]
    })
}
