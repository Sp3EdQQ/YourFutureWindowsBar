//! "Baterie urządzeń": the batteries of wireless mice, keyboards, headsets and gamepads side by
//! side, modelled on opentaskbar's `BluetoothBatteryWidget` (MIT). Each device shows its type icon
//! and level, a bolt while it charges, the warning colour under the low-battery threshold, and is
//! dimmed when the reading is the last one before the device stopped answering.

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::services::clock::now_ms;
use crate::services::device_batteries::{
    DEFAULT_EVERY_MS, DeviceKind, Reading, Source, Wants, device_batteries, device_batteries_poller, poll_now,
};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::svg::{self as s, LineCap, LineJoin, Svg};
use crate::ui::{Align, El, Prop, Sides, row, svg, text};
use crate::util::plural_pl;
use crate::widgets::ui::{Tile, compact_view};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

use super::AMBER;
use super::battery::bolt;

const SETTINGS_URL: &str = "ms-settings:bluetooth";
const STALE_OPACITY: f32 = 0.55;

/// The device type as a Lucide outline icon (lucide.dev, ISC).
pub fn kind_icon(kind: DeviceKind, size: f32, color: &str) -> El {
    let p = s::path;
    let shapes = match kind {
        DeviceKind::Headphones => vec![p(
            "M3 14h3a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a9 9 0 0 1 18 0v7a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3",
        )],
        DeviceKind::Mouse => vec![s::rounded_rect(5.0, 2.0, 14.0, 20.0, 7.0), p("M12 6v4")],
        DeviceKind::Keyboard => vec![
            s::rounded_rect(2.0, 4.0, 20.0, 16.0, 2.0),
            p("M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10"),
        ],
        DeviceKind::Gamepad => vec![
            p("M6 11h4M8 9v4M15 12h.01M18 10h.01"),
            p(
                "M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z",
            ),
        ],
        DeviceKind::Speaker => vec![
            s::rounded_rect(4.0, 2.0, 16.0, 20.0, 2.0),
            p("M12 6h.01"),
            s::circle(12.0, 14.0, 4.0),
            p("M12 14h.01"),
        ],
        DeviceKind::Watch => vec![
            s::circle(12.0, 12.0, 6.0),
            s::polyline("12 10 12 12 13 13"),
            p("m16.13 7.66-.81-4.05a2 2 0 0 0-2-1.61h-2.68a2 2 0 0 0-2 1.61l-.78 4.05"),
            p("m7.88 16.36.8 4a2 2 0 0 0 2 1.61h2.72a2 2 0 0 0 2-1.61l.81-4.05"),
        ],
        DeviceKind::Phone => vec![s::rounded_rect(5.0, 2.0, 14.0, 20.0, 2.0), p("M12 18h.01")],
        DeviceKind::Generic => vec![p("m7 7 10 10-5 5V2l5 5L7 17")],
    };
    let mut icon = Svg::with_box([0.0, 0.0, 24.0, 24.0]);
    for shape in shapes {
        icon = icon.shape(
            shape
                .fill("none")
                .stroke(color)
                .stroke_width(2.0)
                .cap(LineCap::Round)
                .join(LineJoin::Round),
        );
    }
    svg(icon, size, size)
}

/// The threshold under which a device warns, in %.
fn threshold(ctx: &Ctx) -> i32 {
    match ctx.get_str("low").as_str() {
        "10" => 10,
        "30" => 30,
        _ => 20,
    }
}

fn every_ms(ctx: &Ctx) -> u64 {
    ctx.get_str("refresh")
        .parse::<u64>()
        .map_or(DEFAULT_EVERY_MS, |s| s.clamp(15, 300) * 1000)
}

/// opentaskbar's rule: 15 % or less always warns; up to the threshold only while not charging.
pub fn is_low(r: &Reading, threshold: i32) -> bool {
    r.level >= 0 && (r.level <= 15 || (!r.charging && r.level <= threshold))
}

fn is_full(r: &Reading) -> bool {
    r.charging && r.level >= 100
}

pub fn level_text(r: &Reading) -> String {
    match &r.level_text {
        Some(t) => t.clone(),
        None if r.level >= 0 => format!("{}%", r.level),
        None => "—".into(),
    }
}

fn level_color(r: &Reading, threshold: i32) -> &'static str {
    if is_full(r) {
        ui::GREEN
    } else if is_low(r, threshold) {
        if r.level <= 10 { ui::DANGER } else { AMBER }
    } else {
        ui::TEXT
    }
}

/// "5 min", "1 h 20 min": how long ago a reading was taken.
fn ago(ms: f64) -> String {
    let minutes = ((now_ms() - ms) / 60_000.0).round().max(1.0) as i64;
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// One tip line: "G502 X LIGHTSPEED (mysz): 59% · ładowanie · HID++".
pub fn tip_line(r: &Reading) -> String {
    let mut line = format!("{} ({}): {}", r.name, r.kind.label(), level_text(r));
    if r.charging {
        line.push_str(" · ładowanie");
    } else if r.stale {
        line.push_str(&format!(" · ostatni odczyt {} temu", ago(r.sampled_at)));
    }
    if let Some(spare) = r.secondary.filter(|v| (0..=100).contains(v)) {
        line.push_str(&format!(" · bateria zapasowa {spare}%"));
    }
    line.push_str(&format!(" · {}", r.source.label()));
    line
}

fn demo() -> Vec<Reading> {
    let now = now_ms();
    let r = |name: &str, kind, level, source| Reading {
        id: name.into(),
        name: name.into(),
        kind,
        level,
        source,
        sampled_at: now,
        ..Reading::default()
    };
    vec![
        r("G502 X LIGHTSPEED", DeviceKind::Mouse, 59, Source::Logitech),
        Reading {
            charging: true,
            ..r("WH-1000XM4", DeviceKind::Headphones, 82, Source::Bluetooth)
        },
        Reading {
            level_text: Some("Niska".into()),
            ..r("Kontroler Xbox (1)", DeviceKind::Gamepad, 20, Source::XInput)
        },
        Reading {
            stale: true,
            sampled_at: now - 12.0 * 60_000.0,
            ..r("MX Keys", DeviceKind::Keyboard, 35, Source::Logitech)
        },
    ]
}

fn devices(preview: bool) -> Vec<Reading> {
    let live = device_batteries().devices;
    if preview && live.is_empty() { demo() } else { live }
}

/// Icon, level, and a bolt while charging; a thin divider before the next device.
fn device(r: &Reading, threshold: i32, last: bool, compact: bool) -> El {
    let color = level_color(r, threshold);
    let mut cell = row()
        .key(format!("{:?}:{}", r.source, r.id))
        .s(|s| s.align(Align::Center).gap(4).h(20).shrink(0))
        .child(kind_icon(r.kind, 15.0, ui::MUTED));
    if !compact {
        cell = cell.child(text(level_text(r)).s(move |s| {
            s.font_size(ui::tile::lines().primary)
                .weight(600)
                .fg(color)
                .tabular()
                .nowrap()
                .line_height(1.0)
        }));
        if r.charging {
            cell = cell.child(bolt(10.0, Some(if is_full(r) { ui::GREEN } else { "#ffd60a" })));
        }
    }
    if r.stale {
        cell = cell.s(|s| s.opacity(STALE_OPACITY));
    }
    if !last {
        let right = Sides {
            right: Some(9.0),
            ..Sides::default()
        };
        let edge = Sides {
            right: Some(1.0),
            ..Sides::default()
        };
        cell = cell.s(move |s| s.padding(right).border_width(edge).border_color(ui::TRACK));
    }
    cell.s(|s| s.transition(Prop::Opacity, 200.0, crate::ui::Easing::EaseOut))
}

fn config() -> Map<String, Value> {
    json!({ "low": "20", "refresh": "60", "passive": false })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "hardware-device-batteries",
            name: "Baterie urządzeń",
            description: "Poziom baterii myszy, klawiatur, słuchawek i kontrolerów: Bluetooth, odbiorniki USB (Logitech, Razer, SteelSeries, Corsair, HyperX) i kontrolery Xbox.",
            category: Category::System,
        },
        |ctx| {
            // The gallery shows sample devices: no device is asked there.
            if !ctx.is_preview() {
                let c = ctx.clone();
                ctx.hold(device_batteries_poller(move || Wants {
                    every_ms: every_ms(&c),
                    passive: c.get_bool("passive"),
                }));
            }
        },
        |_, ctx, preview| {
            let list = devices(preview);
            let low = threshold(ctx);
            let compact = compact_view(preview);
            let tip = move || {
                let list = devices(preview);
                let mut lines: Vec<String> = list.iter().map(tip_line).collect();
                let lows = list.iter().filter(|r| !r.stale && is_low(r, low)).count();
                if lows > 0 {
                    lines.push(format!(
                        "{lows} {} poniżej {low}%",
                        plural_pl(lows, "urządzenie", "urządzenia", "urządzeń")
                    ));
                }
                lines.push("Kliknięcie: Bluetooth i urządzenia".into());
                lines
            };
            let mut tile = Tile::new()
                .gap(9)
                .on_click(|| launch(SETTINGS_URL))
                .preview(preview)
                .tip(&format!("tip:{}", ctx.instance_id()), tip);
            // The minimal tile on a side edge: the device lowest on battery.
            if let Some(first) = list.iter().find(|r| !r.stale).or(list.first()) {
                tile = tile
                    .icon(kind_icon(first.kind, 16.0, ui::MUTED))
                    .value(level_text(first), Some(level_color(first, low)));
            }
            if list.is_empty() {
                return tile.child(text("—").s(|s| s.font_size(12).fg(ui::MUTED))).build();
            }
            let count = list.len();
            tile.children(list.iter().enumerate().map(|(i, r)| device(r, low, i + 1 == count, compact)))
                .build()
        },
    )
    .config(config)
    .settings(vec![
        Setting::choice("low", "Próg niskiego poziomu baterii", &[("10", "10%"), ("20", "20%"), ("30", "30%")])
            .describe("Poniżej tego poziomu urządzenie, które się nie ładuje, jest wyróżnione. Przy 15% i mniej zawsze."),
        Setting::choice(
            "refresh",
            "Odświeżanie",
            &[("15", "co 15 s"), ("30", "co 30 s"), ("60", "co minutę"), ("120", "co 2 min"), ("300", "co 5 min")],
        )
        .describe("Urządzenia są też odczytywane od razu po podłączeniu lub odłączeniu."),
        Setting::toggle("passive", "Tylko odczyt pasywny").describe(
            "Bez zapytań do odbiorników USB (Logitech, Razer, SteelSeries, Corsair, HyperX): tylko to, co Windows już wie o urządzeniach Bluetooth i kontrolerach Xbox.",
        ),
    ])
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Odśwież teraz", poll_now).icon("download"),
            MenuItem::new("Bluetooth i urządzenia", || launch(SETTINGS_URL)).icon("settings"),
        ]]
    })
    .hidden(|_: &(), ctx| !ctx.is_preview() && device_batteries().devices.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_tips() {
        let mut r = Reading {
            name: "G502 X LIGHTSPEED".into(),
            kind: DeviceKind::Mouse,
            level: 18,
            source: Source::Logitech,
            sampled_at: now_ms(),
            ..Reading::default()
        };
        assert!(is_low(&r, 20) && !is_low(&r, 10));
        r.charging = true;
        assert!(!is_low(&r, 20));
        r.level = 12;
        assert!(is_low(&r, 10));
        assert_eq!(tip_line(&r), "G502 X LIGHTSPEED (mysz): 12% · ładowanie · HID++");
        r.charging = false;
        r.stale = true;
        r.sampled_at = now_ms() - 5.0 * 60_000.0;
        assert_eq!(
            tip_line(&r),
            "G502 X LIGHTSPEED (mysz): 12% · ostatni odczyt 5 min temu · HID++"
        );
        let pad = Reading {
            level: 20,
            level_text: Some("Niska".into()),
            ..Reading::default()
        };
        assert_eq!(level_text(&pad), "Niska");
    }
}
