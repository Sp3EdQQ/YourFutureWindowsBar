//! Ports of `src/widgets/builtin/tray-status.tsx`, `tray-language.tsx` and `tray-clock.tsx`: the
//! right end of the Windows 11 taskbar: network, volume and battery in one block, the input
//! language, and the time over the date.

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::system_flyout::{Page, open_system_flyout, toggle_system_flyout};
use crate::menu::{FLUENT_FONT, MenuItem, hover_tip::with_hover_tip};
use crate::native::desktop::{open_notification_center, open_quick_settings};
use crate::native::locale_format::{clock_shows_seconds, format_date, format_day_month, format_time};
use crate::native::shell_events::{WatchId, on_watch_change};
use crate::native::status::{NetworkKind, next_keyboard_layout};
use crate::services::clock::{ClockUnit, next_boundary, now_ms, on_clock};
use crate::services::status::{Status, language_poller, refresh_language, status, status_poller, wheel_volume};
use crate::services::taskbar_prefs::dock_vertical;
use crate::services::windows::{foreground_app, launch};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, Sides, column, label, pressable, row, text, view};
use crate::widgets::builtin::clock_weather::clock_tip;
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Definition, Meta, Setting, define};

// ---------------------------------------------------------------- network, volume, battery

/// The notification area's system icons are glyphs of Windows' icon font, the same characters the
/// taskbar draws, at its 16 px.
const SIZE: f32 = 16.0;
const DIM: &str = "rgba(245,245,247,0.3)";

fn glyph_text(code: u32, color: &str) -> El {
    label(char::from_u32(code).unwrap_or(' ').to_string(), SIZE, color).s(|s| s.font(FLUENT_FONT).line_height(1.0))
}

/// One glyph; with `under`, the full set of Wi-Fi arcs dimmed under the lit ones.
fn glyph(code: u32, under: Option<u32>) -> El {
    let Some(under) = under else {
        return glyph_text(code, ui::TEXT);
    };
    view()
        .s(|s| s.relative().w(SIZE).h(SIZE))
        .child(view().s(|s| s.absolute().left(0).top(0)).child(glyph_text(under, DIM)))
        .child(
            view()
                .s(|s| s.absolute().left(0).top(0))
                .child(glyph_text(code, ui::TEXT)),
        )
}

/// Wifi1-3 / Wifi (E872-E874, E701); with a warning sign without internet (WifiWarning1-4).
fn network_glyph(s: &Status) -> El {
    match s.network {
        NetworkKind::None => glyph(0xf384, None),
        NetworkKind::Wifi => {
            // Signal quality (0-100) from the WLAN service, in the taskbar's four steps.
            let bars = match s.signal {
                75.. => 4,
                50.. => 3,
                25.. => 2,
                _ => 1,
            };
            if !s.internet {
                glyph(0xeb5f + bars, Some(0xeb63))
            } else {
                glyph([0xe872, 0xe873, 0xe874, 0xe701][bars as usize - 1], Some(0xe701))
            }
        }
        _ => glyph(if s.internet { 0xe839 } else { 0xeb55 }, None),
    }
}

/// Mute (E74F) or Volume0-3 (E992-E995) by level, as the taskbar's speaker.
fn volume_glyph(s: &Status) -> El {
    if !s.has_audio || s.muted {
        return glyph(0xe74f, None);
    }
    glyph(
        match s.volume {
            0 => 0xe992,
            1..=33 => 0xe993,
            34..=66 => 0xe994,
            _ => 0xe995,
        },
        None,
    )
}

/// Battery0-10 and BatteryCharging0-10 in 10 % steps.
const BATTERY: [u32; 11] = [
    0xe850, 0xe851, 0xe852, 0xe853, 0xe854, 0xe855, 0xe856, 0xe857, 0xe858, 0xe859, 0xe83f,
];
const CHARGING: [u32; 11] = [
    0xe85a, 0xe85b, 0xe85c, 0xe85d, 0xe85e, 0xe85f, 0xe860, 0xe861, 0xe862, 0xe83e, 0xea93,
];

fn battery_glyph(s: &Status) -> El {
    let step = ((s.battery.min(100) as f64) / 10.0).round() as usize;
    glyph(if s.charging { CHARGING[step] } else { BATTERY[step] }, None)
}

fn network_tip() -> Vec<String> {
    let s = status();
    let access = if s.internet {
        "Dostęp do Internetu"
    } else {
        "Brak dostępu do Internetu"
    };
    match s.network {
        NetworkKind::None => vec!["Nie połączono".into(), "Brak dostępnych połączeń".into()],
        NetworkKind::Wifi => vec![if s.ssid.is_empty() { "Wi-Fi".into() } else { s.ssid }, access.into()],
        _ => vec!["Sieć".into(), access.into()],
    }
}

/// "Fone de ouvido (CORSAIR …): 36%", with the device's own name, as the taskbar's volume tip.
fn volume_tip() -> Vec<String> {
    let s = status();
    if !s.has_audio {
        return vec!["Nie zainstalowano urządzenia wyjściowego audio".into()];
    }
    let device = if s.audio_device.is_empty() {
        "Głośniki".to_string()
    } else {
        s.audio_device
    };
    vec![if s.muted {
        format!("{device}: wyciszono")
    } else {
        format!("{device}: {}%", s.volume)
    }]
}

/// One of the tile's icons with its own click (the dock's panel), instead of the tile's.
fn own_flyout(icon: El, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| s.row().align(Align::Center).cursor(crate::ui::Cursor::Pointer))
        .child(icon)
}

fn battery_tip() -> Vec<String> {
    let s = status();
    vec![if s.charging {
        format!("Bateria: {}% dostępne (podłączono)", s.battery)
    } else {
        format!("Bateria: pozostało {}%", s.battery)
    }]
}

pub fn status_definition() -> Definition {
    define(
        Meta {
            kind: "tray-status",
            name: "Sieć, głośność i bateria",
            description: "Stan połączenia, głośności i baterii. Głośnik otwiera panel dźwięku z mikserem głośności, reszta kafelka szybkie ustawienia z listą sieci Wi-Fi.",
            category: Category::System,
        },
        |ctx| ctx.hold(status_poller()),
        |_, ctx, preview| {
            let s = status();
            // Each icon has its own tip, as on the taskbar.
            let id = |part: &str| format!("tip:{}:{part}", ctx.instance_id());
            // The dock's own panels, or everything to Windows' quick settings as before.
            let panels = ctx.get_str("click") != "windows" && !preview;
            let mut volume = if panels {
                let anchor = id("volume");
                own_flyout(volume_glyph(&s), move || toggle_system_flyout(Page::Sound, &anchor))
            } else {
                volume_glyph(&s)
            };
            // The wheel over the speaker turns the volume, as on the taskbar.
            if !preview {
                volume = volume.on_wheel(wheel_volume);
            }
            // The quick settings belong to the whole tile (network, battery and the room between
            // the icons): one anchor, so a second click anywhere on it closes the panel again.
            let tile_id = id("tile");
            let network = network_glyph(&s);
            let mut icons = row()
                .s(|s| s.align(Align::Center).gap(10))
                .child(with_hover_tip(
                    network,
                    &id("net"),
                    Rc::new(network_tip),
                    preview,
                    true,
                ))
                .child(with_hover_tip(
                    volume,
                    &id("volume"),
                    Rc::new(volume_tip),
                    preview,
                    true,
                ));
            if s.has_battery {
                icons = icons.child(with_hover_tip(
                    battery_glyph(&s),
                    &id("battery"),
                    Rc::new(battery_tip),
                    preview,
                    true,
                ));
            }
            let tile = Tile::new().padding(Sides::x(12.0)).node_id(&tile_id);
            let tile = if panels {
                let anchor = tile_id.clone();
                tile.on_click(move || toggle_system_flyout(Page::Quick, &anchor))
            } else {
                tile.on_click(open_quick_settings)
            };
            tile.preview(preview)
                .side_full()
                .child(icons)
                .build()
        },
    )
    .side_form_full()
    .config(|| json!({ "click": "panels" }).as_object().cloned().unwrap_or_default())
    .settings(vec![Setting::choice(
        "click",
        "Po kliknięciu",
        &[
            ("panels", "Panele WindowsBar"),
            ("windows", "Szybkie ustawienia Windows"),
        ],
    )])
    .menu(|_: &(), ctx| {
        let anchor = format!("tip:{}:volume", ctx.instance_id());
        let net = format!("tip:{}:net", ctx.instance_id());
        vec![
            vec![
                MenuItem::new("Szybkie ustawienia", move || open_system_flyout(Page::Quick, &net)).icon("\u{E701}"),
                MenuItem::new("Mikser głośności", move || open_system_flyout(Page::Sound, &anchor)).icon("\u{E995}"),
                MenuItem::new("Szybkie ustawienia Windows", open_quick_settings).icon("settings"),
            ],
            vec![
                MenuItem::new("Sieć i Internet", || launch("ms-settings:network")).icon("settings"),
                MenuItem::new("Dźwięk", || launch("ms-settings:sound")).icon("settings"),
                MenuItem::new("Zasilanie i bateria", || launch("ms-settings:powersleep")).icon("settings"),
            ],
        ]
    })
}

// ---------------------------------------------------------------- input language

/// Switches the app in front to the next input language, as Win+Space and the taskbar's language
/// button do. The indicator follows from HSHELL_LANGUAGE; the re-read is for a change the shell
/// does not announce.
fn switch_language() {
    if next_keyboard_layout(foreground_app()).is_some() {
        crate::rt::set_timeout(250, refresh_language);
    }
}

pub fn language_definition() -> Definition {
    define(
        Meta {
            kind: "tray-language",
            name: "Język klawiatury",
            description: "Język i układ klawiatury okna na pierwszym planie. Kliknięcie przełącza układ (Win+Spacja).",
            category: Category::System,
        },
        |ctx| ctx.hold(language_poller()),
        |_, ctx, preview| {
            let s = status();
            let l = ui::tile::lines();
            let tip = || {
                let s = status();
                vec![
                    if s.language_name.is_empty() {
                        s.language.clone()
                    } else {
                        s.language_name.clone()
                    },
                    if s.layout.is_empty() {
                        String::new()
                    } else {
                        format!("Klawiatura {}", s.layout)
                    },
                    "Aby przełączyć, naciśnij Windows + Spacja".into(),
                ]
            };
            Tile::new()
                .on_click(switch_language)
                .preview(preview)
                .side_full()
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .child(
                    column()
                        .s(|st| st.align(Align::Center).gap(l.gap))
                        .child(
                            text(if s.language.is_empty() {
                                "–".to_string()
                            } else {
                                s.language.clone()
                            })
                            .s(|st| {
                                st.font_size(l.primary)
                                    .weight(600)
                                    .fg(ui::TEXT)
                                    .line_height(l.line_height)
                            }),
                        )
                        .child(text(s.layout.clone()).s(|st| {
                            st.font_size(l.secondary)
                                .weight(500)
                                .fg(ui::MUTED)
                                .line_height(l.line_height)
                        })),
                )
                .build()
        },
    )
    .side_form_full()
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Przełącz język klawiatury", switch_language).icon("chevron-right"),
            MenuItem::new("Ustawienia języka", || launch("ms-settings:regionlanguage")).icon("settings"),
        ]]
    })
}

// ---------------------------------------------------------------- taskbar clock

/// The clock's moment and whether Windows shows seconds (Explorer\Advanced ShowSecondsInSystemClock).
#[derive(Clone, Copy, PartialEq)]
struct ClockState {
    now: f64,
    seconds: bool,
}

fn clock_config() -> Map<String, Value> {
    json!({ "showDate": true }).as_object().cloned().unwrap_or_default()
}

pub fn clock_definition() -> Definition {
    define(
        Meta {
            kind: "tray-clock",
            name: "Zegar paska",
            description: "Godzina i data w formatach regionalnych Windows. Kliknięcie otwiera centrum powiadomień.",
            category: Category::Clock,
        },
        |ctx| {
            let state = Store::new(ClockState {
                now: now_ms(),
                seconds: clock_shows_seconds(),
            });
            let seconds = Rc::new(Cell::new(state.value().seconds));
            // One wake per shown minute (or second), on the shared clock, as Explorer's clock does.
            let unit = seconds.clone();
            let s = state.clone();
            let sub = Rc::new(on_clock(
                Rc::new(move |now, covered| {
                    if covered {
                        None
                    } else {
                        Some(next_boundary(
                            if unit.get() {
                                ClockUnit::Second
                            } else {
                                ClockUnit::Minute
                            },
                            now,
                        ))
                    }
                }),
                move |now| s.update(|c| c.now = now),
            ));
            // Windows' "show seconds", re-read when the key changes instead of on every tick.
            let (s, sub2) = (state.clone(), sub.clone());
            ctx.hold(on_watch_change(
                &[WatchId::Advanced],
                move || {
                    let next = clock_shows_seconds();
                    if next == seconds.get() {
                        return;
                    }
                    seconds.set(next);
                    s.set(ClockState {
                        now: now_ms(),
                        seconds: next,
                    });
                    sub2.update();
                },
                150,
            ));
            ctx.on_dispose(move || sub.cancel());
            state
        },
        |state, ctx, preview| {
            let c = state.value();
            let l = ui::tile::lines();
            let time = format_time(c.now, c.seconds, false);
            // A side-edge column is narrow: the date without its year ("19/11"), as Windows' vertical taskbar shows it.
            let vertical = dock_vertical() && !preview;
            let date = if vertical {
                format_day_month(c.now)
            } else {
                format_date(c.now, false)
            };
            let line = |t: String| {
                text(t).s(|s| {
                    s.font_size(l.primary)
                        .weight(400)
                        .fg(ui::TEXT)
                        .tabular()
                        .line_height(l.line_height)
                })
            };
            let mut col = column()
                .s(|s| s.align(if vertical { Align::Center } else { Align::End }).gap(l.gap))
                .child(line(time));
            // Windows 11 draws the date as the time: same size, same colour, right-aligned under it.
            if ctx.get("showDate") != Value::Bool(false) {
                col = col.child(line(date));
            }
            Tile::new()
                .on_click(open_notification_center)
                .preview(preview)
                .side_full()
                .tip(&format!("tip:{}", ctx.instance_id()), clock_tip)
                .child(col)
                .build()
        },
    )
    .config(clock_config)
    .side_form_full()
    .settings(vec![Setting::toggle("showDate", "Pokazuj datę")])
    .menu(|_: &Store<ClockState>, _| {
        vec![vec![
            MenuItem::new("Powiadomienia i kalendarz", open_notification_center).icon("bell"),
            MenuItem::new("Dostosuj datę i godzinę", || launch("ms-settings:dateandtime")).icon("settings"),
            MenuItem::new("Otwórz Zegar Windows", || launch("ms-clock:")).icon("bell"),
        ]]
    })
}
