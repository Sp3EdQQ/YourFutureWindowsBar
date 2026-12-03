//! The dock's own system flyouts, opened from its tiles the way the taskbar's tray icons open
//! Windows' quick settings: the sound panel (output and input volume, the devices to play and
//! record on, and the per-app volume mixer), and quick settings (the Wi-Fi, Bluetooth and Night
//! Light toggles, shortcuts to Windows' own, and the Wi-Fi network list).
//!
//! One window, activated when it opens (Esc closes it, and so does a click anywhere else: light
//! dismiss), placed above the tile that opened it. A second click on that tile closes it. The
//! data each page shows is read only while it is open.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::fluent_glyph;
use super::hover_tip::hide_tip;
use crate::native::audio_sessions::AudioDevice;
use crate::native::dock_window::{Area, DockWindow};
use crate::native::status::AudioFlow;
use crate::native::wifi::Network;
use crate::native::win32::{cursor_pos, monitor_at};
use crate::rt;
use crate::services::actions_state::{actions, mic_poller, toggle_mic_mute};
use crate::services::audio_mixer::{
    AppVolume, DEVICES, MIXER, change_mic_volume, choose_device, set_app_muted, set_app_volume, watch_mixer,
};
use crate::services::icons::icon_for;
use crate::services::quick_settings::{
    Toggle, WifiBusy, WifiList, connect_selected, look_again, quick, rescan, select_network, set_password,
    set_remember, toggle, watch_quick, watch_wifi, wifi_list,
};
use crate::services::status::{change_volume, status, status_poller, toggle_mute};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::controls::{InputOptions, input_with, slider, switch};
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, on_any_press, open};
use crate::ui::{
    Align, Animation, Cursor, Easing, El, Fit, Justify, Length, Sides, StateStyle, TextAlign, column, image, label,
    pressable, row, scroll, view,
};
use crate::util::Unsub;

const TITLE: &str = "WindowsBar System";
const WIDTH: f32 = 360.0;
const GAP: f32 = 8.0;
const PANEL_ID: &str = "system-flyout-panel";
/// An opaque disc over an icon (the mute mark): the theme's popup surface.
const SURFACE: &str = "var(--surface)";
const LINE: &str = "rgba(var(--ink),0.07)";
const HOVER: &str = "rgba(var(--ink),0.08)";

/// What the flyout shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Page {
    /// Output volume and the volume mixer.
    #[default]
    Sound,
    /// The toggles and shortcuts.
    Quick,
    /// The Wi-Fi networks in range.
    Wifi,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    shown: bool,
    page: Page,
    /// The dock node it opened from (its centre places the flyout; a click on it toggles).
    anchor: String,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    last_bounds: (i32, i32, i32, i32),
    /// What the open page reads, released when it closes.
    holds: Vec<Unsub>,
}

/// What the open page shows besides its data (a list folded open), reset when it closes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Ui {
    /// The device list shown under its volume.
    devices: Option<AudioFlow>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
    static UI: Store<Ui> = Store::default();
}

fn ui_state() -> Ui {
    UI.with(|u| u.get().clone())
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

// ---------------------------------------------------------------- shared parts

fn nowrap(text: impl Into<String>, size: f32, color: &str) -> El {
    label(text.into(), size, color).s(|s| s.nowrap().ellipsis().clip())
}

/// A round button with one glyph, as quick settings draws its mute buttons.
fn glyph_button(code: u32, size: f32, background: Option<&'static str>, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.w(size)
                .h(size)
                .radius(size / 2.0)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(background.unwrap_or("rgba(var(--ink),0)"))
                .hover(StateStyle::new().bg(background.unwrap_or(HOVER)))
        })
        .child(fluent_glyph(code, (size * 0.5).round(), ui::TEXT))
}

fn heading(text: &str) -> El {
    label(text.to_string(), 12, ui::MUTED).s(|s| s.weight(600))
}

fn divider() -> El {
    view().s(|s| s.h(1).bg(LINE))
}

/// A link-like row at the panel's foot ("Więcej ustawień głośności").
fn footer_link(text: &str, uri: &'static str) -> El {
    pressable()
        .on_click(move || {
            close_system_flyout();
            launch(uri);
        })
        .s(|s| {
            s.row()
                .align(Align::Center)
                .justify(Justify::Between)
                .h(32)
                .padding((0.0, 8.0))
                .radius(6)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg(HOVER))
        })
        .child(label(text.to_string(), 12, ui::TEXT))
        .child(fluent_glyph(0xe76c, 10.0, ui::MUTED))
}

fn error_line(error: Option<String>) -> Option<El> {
    error.map(|e| {
        row()
            .s(|s| s.align(Align::Center).gap(6))
            .child(fluent_glyph(0xe783, 12.0, ui::DANGER))
            .child(label(e, 11.5, ui::DANGER).s(|s| s.flex(1).min_w(0)))
    })
}

/// Volume0-3 (E992-E995) or Mute (E74F), as quick settings' speaker button.
pub fn speaker_glyph(level: u32, muted: bool) -> u32 {
    if muted {
        return 0xe74f;
    }
    match level {
        0 => 0xe992,
        1..=33 => 0xe993,
        34..=66 => 0xe994,
        _ => 0xe995,
    }
}

/// A dot that pulses while Windows applies a change.
fn busy_dot() -> El {
    view().s(|s| {
        s.w(8).h(8).radius(4).shrink(0).bg(ui::BLUE).animation(Some(
            Animation::new(StateStyle::new().opacity(0.2), 700.0)
                .infinite()
                .alternate()
                .easing(Easing::EaseInOut),
        ))
    })
}

/// A slider with its level after it.
fn level_slider(level: u32, on_change: impl Fn(f64) + 'static) -> El {
    row()
        .s(|s| s.align(Align::Center).gap(8).flex(1).min_w(0))
        .child(
            view()
                .s(|s| s.flex(1).min_w(0))
                .child(slider(level as f64, 0.0, 100.0, 1.0, on_change)),
        )
        .child(label(level.to_string(), 12, ui::MUTED).s(|s| s.w(26).text_align(TextAlign::End).tabular()))
}

// ---------------------------------------------------------------- sound page

fn output_volume() -> El {
    let s = status();
    if !s.has_audio {
        return label("Nie zainstalowano urządzenia wyjściowego audio", 12, ui::MUTED);
    }
    let level = if s.muted { 0 } else { s.volume };
    row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(glyph_button(speaker_glyph(s.volume, s.muted), 32.0, None, toggle_mute))
        .child(level_slider(level, change_volume))
}

fn input_volume() -> El {
    let a = actions();
    if !a.has_mic {
        return label("Nie znaleziono urządzeń wejściowych", 12, ui::MUTED);
    }
    let level = if a.mic_muted { 0 } else { a.mic_level };
    row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(glyph_button(
            if a.mic_muted { 0xec54 } else { 0xe720 },
            32.0,
            if a.mic_muted {
                Some("rgba(255,69,58,0.22)")
            } else {
                None
            },
            toggle_mic_mute,
        ))
        .child(level_slider(level, change_mic_volume))
}

/// Headphones (E7F6) when the name says so, as Windows picks the endpoint's icon; else speakers
/// (E7F5); a microphone (E720) for input.
fn device_glyph(flow: AudioFlow, name: &str) -> u32 {
    if flow == AudioFlow::Capture {
        return 0xe720;
    }
    let n = name.to_lowercase();
    let headphones = [
        "słuchawk",
        "sluchawk",
        "headphone",
        "headset",
        "earphone",
        "earbud",
        "airpods",
        "buds",
    ];
    if headphones.iter().any(|h| n.contains(h)) {
        0xe7f6
    } else {
        0xe7f5
    }
}

fn device_row(flow: AudioFlow, d: &AudioDevice, switching: Option<&str>) -> El {
    let busy = switching == Some(d.id.as_str());
    let blocked = switching.is_some();
    let chosen = d.default;
    let mut item = pressable().key(d.id.clone()).s(move |s| {
        s.row()
            .align(Align::Center)
            .gap(10)
            .h(36)
            .padding((0.0, 10.0))
            .radius(6)
            .shrink(0)
            .bg(if chosen {
                "rgba(var(--ink),0.07)"
            } else {
                "rgba(var(--ink),0)"
            })
            .cursor(if blocked { Cursor::Default } else { Cursor::Pointer })
            .hover(StateStyle::new().bg(HOVER))
    });
    if !blocked && !chosen {
        let id = d.id.clone();
        item = item.on_click(move || choose_device(&id));
    }
    // The chosen one carries the accent bar, as Windows' output picker.
    item = item
        .child(view().s(move |s| {
            s.w(3)
                .h(16)
                .radius(2)
                .shrink(0)
                .bg(if chosen { ui::BLUE } else { "rgba(var(--ink),0)" })
        }))
        .child(fluent_glyph(device_glyph(flow, &d.name), 15.0, ui::TEXT))
        .child(nowrap(d.name.clone(), 12.0, ui::TEXT).s(|s| s.flex(1).min_w(0)));
    if busy {
        item = item.child(label("Przełączanie…", 11, ui::MUTED)).child(busy_dot());
    } else if chosen {
        item = item.child(fluent_glyph(0xe73e, 12.0, ui::BLUE));
    }
    item
}

/// The flow's default device under its volume; a click folds the list of all of them open, and a
/// click on another makes it the default.
fn device_picker(flow: AudioFlow) -> Option<El> {
    let d = DEVICES.with(|d| d.get().clone());
    let list = d.list(flow);
    if list.is_empty() {
        return None;
    }
    let open = ui_state().devices == Some(flow);
    let current = match list.iter().find(|x| x.default) {
        Some(x) => x.name.clone(),
        None if flow == AudioFlow::Render => "Wybierz urządzenie wyjściowe".to_string(),
        None => "Wybierz urządzenie wejściowe".to_string(),
    };
    let switching = d.switching.as_deref().filter(|id| list.iter().any(|x| x.id == *id));
    let head = pressable()
        .on_click(move || UI.with(|u| u.update(|u| u.devices = if open { None } else { Some(flow) })))
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(10)
                .h(32)
                .padding((0.0, 10.0))
                .radius(6)
                .cursor(Cursor::Pointer)
                .bg("rgba(var(--ink),0.04)")
                .hover(StateStyle::new().bg(HOVER))
        })
        .child(fluent_glyph(device_glyph(flow, &current), 14.0, ui::MUTED))
        .child(nowrap(current, 12.0, ui::TEXT).s(|s| s.flex(1).min_w(0)))
        .child(if switching.is_some() && !open {
            Some(busy_dot())
        } else {
            None
        })
        .child(fluent_glyph(if open { 0xe70e } else { 0xe70d }, 10.0, ui::MUTED));
    let mut out = column().s(|s| s.gap(2)).child(head);
    if open {
        out = out.child(
            column()
                .s(|s| s.gap(2).padding((4.0, 0.0)))
                .children(list.iter().map(|x| device_row(flow, x, switching))),
        );
    }
    Some(out)
}

/// The app's icon; a click mutes it, as in Windows 11's mixer (muted: dimmed, with the mute mark).
fn app_icon(app: &AppVolume) -> El {
    let picture = if app.icon.is_empty() {
        None
    } else {
        icon_for(&app.icon, 24.0)
    };
    let inner = match picture {
        Some(p) => image(p, 24, 24, Fit::Contain).s(|s| s.radius(0)),
        None => fluent_glyph(if app.system { 0xe7f5 } else { 0xe8d6 }, 18.0, ui::TEXT),
    };
    let muted = app.muted;
    let ids = app.ids.clone();
    let mut b = pressable()
        .on_click(move || set_app_muted(&ids, !muted))
        .s(|s| {
            s.relative()
                .w(36)
                .h(36)
                .radius(6)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg(HOVER))
        })
        .child(view().s(move |s| s.opacity(if muted { 0.4 } else { 1.0 })).child(inner));
    if muted {
        b = b.child(
            view()
                .s(|s| {
                    s.absolute()
                        .right(1)
                        .bottom(1)
                        .w(16)
                        .h(16)
                        .radius(8)
                        .bg(SURFACE)
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(fluent_glyph(0xe74f, 10.0, ui::TEXT)),
        );
    }
    b
}

const APP_ROW: f32 = 46.0;
const APP_GAP: f32 = 4.0;
/// Rows shown before the list scrolls.
const APP_ROWS: f32 = 5.0;

fn app_row(app: &AppVolume) -> El {
    let ids = app.ids.clone();
    let level = if app.muted { 0 } else { app.level };
    row()
        .key(app.ids.first().cloned().unwrap_or_default())
        .s(|s| s.align(Align::Center).gap(8).h(APP_ROW).shrink(0))
        .child(app_icon(app))
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(2).justify(Justify::Center))
                // The name starts where the slider's track does (half a thumb in).
                .child(
                    view()
                        .s(|s| s.h(16).shrink(0).padding((0.0, 9.0)).min_w(0))
                        .child(nowrap(app.name.clone(), 12.0, ui::TEXT)),
                )
                .child(
                    view()
                        .s(|s| s.h(20).shrink(0).row())
                        .child(level_slider(level, move |v| set_app_volume(&ids, v))),
                ),
        )
}

fn mixer_section() -> El {
    let m = MIXER.with(|m| m.get().clone());
    let mut out = column().s(|s| s.gap(6)).child(heading("Mikser głośności"));
    if !m.loaded {
        out = out.child(label("Wczytywanie…", 12, ui::MUTED));
    } else if m.apps.is_empty() {
        out = out.child(label("Żadna aplikacja nie odtwarza teraz dźwięku", 12, ui::MUTED));
    } else {
        let n = m.apps.len() as f32;
        let height = (n * APP_ROW + (n - 1.0) * APP_GAP).min(APP_ROWS * (APP_ROW + APP_GAP) - APP_GAP / 2.0);
        out = out.child(
            scroll()
                .s(move |s| s.h(height))
                .child(column().s(|s| s.gap(APP_GAP)).children(m.apps.iter().map(app_row))),
        );
    }
    out.child(error_line(m.error))
}

fn sound_page() -> El {
    column()
        .s(|s| s.gap(12))
        .child(
            row()
                .s(|s| s.align(Align::Center).justify(Justify::Between).h(28))
                .child(label("Dźwięk", 14, ui::TEXT).s(|s| s.weight(650)))
                .child(glyph_button(0xe713, 28.0, None, || {
                    close_system_flyout();
                    launch("ms-settings:sound");
                })),
        )
        .child(
            column()
                .s(|s| s.gap(6))
                .child(heading("Dane wyjściowe"))
                .child(output_volume())
                .child(device_picker(AudioFlow::Render)),
        )
        .child(
            column()
                .s(|s| s.gap(6))
                .child(heading("Dane wejściowe"))
                .child(input_volume())
                .child(device_picker(AudioFlow::Capture)),
        )
        .child(error_line(DEVICES.with(|d| d.get().error.clone())))
        .child(divider())
        .child(mixer_section())
        .child(divider())
        .child(footer_link("Więcej ustawień głośności", "ms-settings:apps-volume"))
}

// ---------------------------------------------------------------- quick settings page

/// A button with a label: Windows 11's accent button, or its standard one.
fn text_button(text: &str, primary: bool, enabled: bool, on_click: impl Fn() + 'static) -> El {
    let mut b = pressable().s(move |s| {
        let s = s
            .h(30)
            .padding((0.0, 14.0))
            .radius(6)
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .bg(if primary { ui::BLUE } else { "rgba(var(--ink),0.08)" })
            .border_width(1)
            .border_color("rgba(var(--ink),0.06)");
        if enabled {
            s.cursor(Cursor::Pointer).hover(StateStyle::new().bg(if primary {
                "#2f95ff"
            } else {
                "rgba(var(--ink),0.12)"
            }))
        } else {
            s.opacity(0.45)
        }
    });
    if enabled {
        b = b.on_click(on_click);
    }
    b.child(label(text.to_string(), 12, if primary { "#ffffff" } else { ui::TEXT }).s(|s| s.weight(500)))
}

/// A check box with its label, as Windows' "Połącz automatycznie".
fn checkbox(checked: bool, text: &str, on_change: impl Fn(bool) + 'static) -> El {
    pressable()
        .on_click(move || on_change(!checked))
        .s(|s| s.row().align(Align::Center).gap(8).cursor(Cursor::Pointer))
        .child(
            view()
                .s(move |s| {
                    s.w(18)
                        .h(18)
                        .radius(4)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .bg(if checked { ui::BLUE } else { "rgba(0,0,0,0.1)" })
                        .border_width(1)
                        .border_color(if checked { ui::BLUE } else { "rgba(var(--ink),0.55)" })
                })
                .child(if checked {
                    Some(fluent_glyph(0xe73e, 11.0, "#ffffff"))
                } else {
                    None
                }),
        )
        .child(label(text.to_string(), 12, ui::TEXT))
}

/// One tile of the quick settings grid: a button (accent-filled when on, pulsing while Windows
/// applies a change, with a chevron to its page when it has one), its name and its state.
struct QuickTile {
    label: &'static str,
    glyph: u32,
    on: bool,
    busy: bool,
    enabled: bool,
    /// The state under the name (None for a shortcut).
    line: Option<String>,
    error: bool,
    click: Rc<dyn Fn()>,
    more: Option<Rc<dyn Fn()>>,
}

fn quick_tile(t: QuickTile) -> El {
    let (on, busy, enabled) = (t.on, t.busy, t.enabled);
    let fg = if on { "#ffffff" } else { ui::TEXT };
    let fill = if on { ui::BLUE } else { "rgba(var(--ink),0.07)" };
    let hover = if on { "var(--accent)" } else { "rgba(var(--ink),0.12)" };
    let click = t.click.clone();
    let mut main = pressable().s(move |s| {
        let s = s.flex(1).h(46).align(Align::Center).justify(Justify::Center);
        if enabled && !busy {
            s.cursor(Cursor::Pointer).hover(StateStyle::new().bg(hover))
        } else {
            s
        }
    });
    if enabled && !busy {
        main = main.on_click(move || click());
    }
    main = main.child(fluent_glyph(t.glyph, 16.0, fg));
    let mut button = row()
        .s(move |s| {
            let s = s
                .h(46)
                .radius(8)
                .clip()
                .bg(fill)
                .border_width(1)
                .border_color("rgba(var(--ink),0.06)")
                .opacity(if enabled { 1.0 } else { 0.45 });
            if busy {
                s.animation(Some(
                    Animation::new(StateStyle::new().opacity(0.5), 700.0)
                        .infinite()
                        .alternate()
                        .easing(Easing::EaseInOut),
                ))
            } else {
                s
            }
        })
        .child(main);
    if let Some(more) = t.more {
        button = button
            .child(view().s(move |s| {
                // On the accent the divider stays white, as the tile's glyphs do.
                s.w(1).h(22).bg(if on {
                    "rgba(255,255,255,0.35)"
                } else {
                    "rgba(var(--ink),0.1)"
                })
            }))
            .child(
                pressable()
                    .on_click(move || more())
                    .s(move |s| {
                        s.w(30)
                            .h(46)
                            .shrink(0)
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .cursor(Cursor::Pointer)
                            .hover(StateStyle::new().bg(hover))
                    })
                    .child(fluent_glyph(0xe76c, 10.0, fg)),
            );
    }
    let error = t.error;
    column()
        .s(|s| s.flex(1).min_w(0).gap(4))
        .child(button)
        .child(nowrap(t.label, 12.0, ui::TEXT).s(|s| s.text_align(TextAlign::Center)))
        .child(t.line.map(|line| {
            nowrap(line, 10.5, if error { ui::DANGER } else { ui::MUTED }).s(|s| s.text_align(TextAlign::Center).h(14))
        }))
}

fn toggle_tile(t: Toggle, glyph: u32, more: Option<Rc<dyn Fn()>>) -> El {
    let q = quick();
    let pending = q.pending(t);
    quick_tile(QuickTile {
        label: t.label(),
        glyph,
        // While switching, the tile already shows where it is going.
        on: pending.or(q.get(t)).unwrap_or(false),
        busy: pending.is_some(),
        enabled: q.get(t).is_some(),
        // A refusal says why in place of the state (the fill still shows the state).
        line: Some(match q.error(t).filter(|_| pending.is_none()) {
            Some(e) => e.to_string(),
            None => q.status_line(t),
        }),
        error: q.error(t).is_some() && pending.is_none(),
        click: Rc::new(move || toggle(t)),
        more,
    })
}

/// A quick settings shortcut: a tile that opens what Windows has for it.
fn shortcut_tile(text: &'static str, glyph: u32, run: fn()) -> El {
    quick_tile(QuickTile {
        label: text,
        glyph,
        on: false,
        busy: false,
        enabled: true,
        line: None,
        error: false,
        click: Rc::new(move || {
            close_system_flyout();
            run();
        }),
        more: None,
    })
}

/// Windows' own flyouts behind a shortcut: the shell may take the foreground for them.
fn shortcut_keys(keys: &'static [u8]) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
        );
    }
    crate::native::win32::tap_keys(keys);
}

fn quick_page() -> El {
    let settings = |uri: &'static str| -> Rc<dyn Fn()> {
        Rc::new(move || {
            close_system_flyout();
            launch(uri);
        })
    };
    let grid_row = |a: El, b: El, c: El| row().s(|s| s.gap(8)).child(a).child(b).child(c);
    column()
        .s(|s| s.gap(14))
        .child(
            row()
                .s(|s| s.align(Align::Center).justify(Justify::Between).h(28))
                .child(label("Szybkie ustawienia", 14, ui::TEXT).s(|s| s.weight(650)))
                .child(glyph_button(0xe713, 28.0, None, || {
                    close_system_flyout();
                    launch("ms-settings:");
                })),
        )
        .child(grid_row(
            toggle_tile(Toggle::Wifi, 0xe701, Some(Rc::new(|| switch_page(Page::Wifi)))),
            toggle_tile(Toggle::Bluetooth, 0xe702, Some(settings("ms-settings:bluetooth"))),
            toggle_tile(Toggle::NightLight, 0xe708, Some(settings("ms-settings:nightlight"))),
        ))
        .child(grid_row(
            shortcut_tile("Tryb samolotowy", 0xe709, || launch("ms-settings:network-airplanemode")),
            shortcut_tile("Hotspot mobilny", 0xe704, || {
                launch("ms-settings:network-mobilehotspot")
            }),
            // Win+K: Windows' own cast flyout.
            shortcut_tile("Przesyłanie", 0xec15, || shortcut_keys(&[0x5b, 0x4b])),
        ))
        .child(grid_row(
            shortcut_tile("Ułatwienia dostępu", 0xe776, || launch("ms-settings:easeofaccess")),
            // Win+Ctrl+L turns live captions on and off.
            shortcut_tile("Napisy na żywo", 0xe7f0, || shortcut_keys(&[0x5b, 0x11, 0x4c])),
            // Focus sessions live in the Clock app.
            shortcut_tile("Skupienie", 0xf272, || launch("ms-clock:")),
        ))
        .child(divider())
        .child(footer_link("Ustawienia sieci i Internetu", "ms-settings:network"))
}

// ---------------------------------------------------------------- Wi-Fi page

/// Wifi1-3 / Wifi (E872-E874, E701) by signal quality, as the taskbar's network icon.
fn signal_glyph(signal: u32) -> u32 {
    match signal {
        75.. => 0xe701,
        50.. => 0xe874,
        25.. => 0xe873,
        _ => 0xe872,
    }
}

fn network_details(n: &Network) -> String {
    match (n.connected, n.secured) {
        (true, true) => "Połączono, zabezpieczona".into(),
        (true, false) => "Połączono, otwarta".into(),
        (false, _) => n.security().into(),
    }
}

const PASSWORD_ID: &str = "system-flyout-wifi-key";
const NETWORK_ROW: f32 = 46.0;
const NETWORK_ROWS: f32 = 6.0;

/// What the selected network offers: disconnect, or connect (with its key when it has none saved).
fn network_actions(n: &Network, w: &WifiList) -> Option<El> {
    let busy = w.busy.is_some();
    if n.connected {
        let working = matches!(&w.busy, Some(WifiBusy::Disconnecting(s)) if *s == n.ssid);
        return Some(
            row()
                .s(|s| s.justify(Justify::End).align(Align::Center).gap(8))
                .child(if working { Some(busy_dot()) } else { None })
                .child(text_button(
                    if working { "Rozłączanie…" } else { "Rozłącz" },
                    false,
                    !busy,
                    connect_selected,
                )),
        );
    }
    if !n.usable() {
        return Some(row().s(|s| s.justify(Justify::End)).child(text_button(
            "Otwórz ustawienia",
            false,
            true,
            || {
                close_system_flyout();
                launch("ms-settings:network-wifi");
            },
        )));
    }
    let working = matches!(&w.busy, Some(WifiBusy::Connecting(s)) if *s == n.ssid);
    let mut out = column().s(|s| s.gap(8));
    if n.needs_password() && !working {
        out = out.child(input_with(
            PASSWORD_ID,
            "",
            "Wprowadź klucz zabezpieczeń sieci",
            InputOptions {
                secret: true,
                max_len: Some(64),
                on_submit: Some(Rc::new(|_| connect_selected())),
                ..InputOptions::default()
            },
            set_password,
        ));
    }
    let mut actions = row().s(|s| s.align(Align::Center).gap(8));
    actions = if n.profile.is_empty() {
        actions.child(checkbox(w.remember, "Połącz automatycznie", set_remember))
    } else {
        actions
    };
    actions = actions
        .child(view().s(|s| s.flex(1)))
        .child(if working { Some(busy_dot()) } else { None })
        .child(text_button(
            if working { "Łączenie…" } else { "Połącz" },
            true,
            !busy,
            connect_selected,
        ));
    Some(out.child(actions))
}

fn network_row(n: &Network, w: &WifiList) -> El {
    let selected = w.selected.as_deref() == Some(n.ssid.as_str());
    let ssid = n.ssid.clone();
    let head = pressable()
        .on_click(move || select_network(&ssid))
        .s(|s| {
            s.row()
                .align(Align::Center)
                .gap(12)
                .h(NETWORK_ROW)
                .padding((0.0, 10.0))
                .cursor(Cursor::Pointer)
                .radius(6)
                .hover(StateStyle::new().bg(HOVER))
        })
        .child(
            view()
                .s(|s| s.relative().w(18).h(18).shrink(0))
                .child(
                    view()
                        .s(|s| s.absolute().left(0).top(0))
                        .child(fluent_glyph(0xe701, 16.0, ui::FAINT)),
                )
                .child(view().s(|s| s.absolute().left(0).top(0)).child(fluent_glyph(
                    signal_glyph(n.signal),
                    16.0,
                    ui::TEXT,
                )))
                .child(if n.secured {
                    Some(
                        view()
                            .s(|s| s.absolute().right(-4).bottom(-3))
                            .child(fluent_glyph(0xe72e, 9.0, ui::TEXT)),
                    )
                } else {
                    None
                }),
        )
        .child(
            column()
                .s(|s| s.flex(1).min_w(0).gap(1))
                .child(nowrap(n.name.clone(), 12.5, ui::TEXT).s(|s| s.weight(if n.connected { 600 } else { 400 })))
                .child(nowrap(network_details(n), 11.0, ui::MUTED)),
        );
    let mut item = column()
        .key(n.ssid.clone())
        .s(move |s| {
            s.radius(6).shrink(0).bg(if selected {
                "rgba(var(--ink),0.06)"
            } else {
                "rgba(var(--ink),0)"
            })
        })
        .child(head);
    if selected && let Some(actions) = network_actions(n, w) {
        item = item.child(view().s(|s| s.padding(Sides::all(10.0).top(0.0))).child(actions));
    }
    item
}

fn wifi_page() -> El {
    let w = wifi_list();
    let q = quick();
    let radio = q.get(Toggle::Wifi);
    let pending = q.pending(Toggle::Wifi);
    let mut header = row()
        .s(|s| s.align(Align::Center).gap(6).h(28))
        .child(glyph_button(0xe72b, 28.0, None, || switch_page(Page::Quick)))
        .child(label("Wi-Fi", 14, ui::TEXT).s(|s| s.weight(650).flex(1)));
    if pending.is_some() {
        header = header
            .child(label(q.status_line(Toggle::Wifi), 11, ui::MUTED))
            .child(busy_dot());
    }
    header = header.child(switch(
        pending.or(radio).unwrap_or(false),
        radio.is_none() || pending.is_some(),
        |_| toggle(Toggle::Wifi),
    ));
    let (line, error, working) = match (&w.busy, &w.message) {
        (Some(WifiBusy::Loading), _) => ("Wczytywanie sieci…".to_string(), false, true),
        (Some(WifiBusy::Scanning), _) => ("Wyszukiwanie sieci…".to_string(), false, true),
        (Some(WifiBusy::Connecting(_)), _) => ("Łączenie…".to_string(), false, true),
        (Some(WifiBusy::Disconnecting(_)), _) => ("Rozłączanie…".to_string(), false, true),
        (None, Some((m, e))) => (m.clone(), *e, false),
        (None, None) => ("Dostępne sieci".to_string(), false, false),
    };
    let wifi_error = q
        .error(Toggle::Wifi)
        .filter(|_| pending.is_none())
        .map(|e| format!("Wi-Fi: {e}"));
    let status = row()
        .s(|s| s.align(Align::Center).gap(8).min_h(28))
        .child(if error {
            Some(fluent_glyph(0xe783, 12.0, ui::DANGER))
        } else {
            None
        })
        .child(label(line, 12, if error { ui::DANGER } else { ui::MUTED }).s(|s| s.flex(1).min_w(0)))
        .child(if working { Some(busy_dot()) } else { None })
        .child(if w.busy.is_none() {
            Some(glyph_button(0xe72c, 28.0, None, rescan))
        } else {
            None
        });
    let mut page = column()
        .s(|s| s.gap(10))
        .child(header)
        .child(status)
        .child(error_line(wifi_error));
    if !w.networks.is_empty() {
        let rows = w.networks.len() as f32;
        // Room for the open row's password and buttons; the list scrolls past six rows.
        let extra = if w.selected_network().is_some() { 90.0 } else { 0.0 };
        let height = (rows * (NETWORK_ROW + 2.0) + extra).min(NETWORK_ROWS * (NETWORK_ROW + 2.0) + extra);
        page = page.child(
            scroll().s(move |s| s.h(height)).child(
                column()
                    .s(|s| s.gap(2))
                    .children(w.networks.iter().map(|n| network_row(n, &w))),
            ),
        );
    }
    page.child(divider())
        .child(footer_link("Więcej ustawień Wi-Fi", "ms-settings:network-wifi"))
}

// ---------------------------------------------------------------- the window

fn panel() -> El {
    let page = with(|s| s.page);
    let content = match page {
        Page::Sound => sound_page(),
        Page::Quick => quick_page(),
        Page::Wifi => wifi_page(),
    };
    column()
        .id(PANEL_ID)
        .on_size(|w, h| rt::post(move || resized(w, h)))
        .s(|s| {
            s.align_self(Align::Start)
                .shrink(0)
                .w(WIDTH)
                .padding(14)
                .radius(10)
                .bg(crate::theme::menu_background())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
        })
        .child(content)
}

/// The panel alone, for offscreen captures.
pub fn panel_view(page: Page) -> El {
    with(|s| s.page = page);
    view().s(|s| s.w(Length::Pct(100.0)).padding(8)).child(panel())
}

fn flyout_view() -> El {
    view().child(panel())
}

fn resized(w: f32, h: f32) {
    let shown = with(|s| {
        s.size = (w, h);
        s.shown
    });
    if shown {
        place();
    }
}

/// Above the dock, centred on the tile, kept on screen.
fn place() {
    let (win, (w, h), scale, area, cursor_x, anchor) =
        with(|s| (s.window.clone(), s.size, s.scale, s.area, s.cursor_x, s.anchor.clone()));
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 {
        return;
    }
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    let center = DockWindow::node_center(&anchor).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(Some(&anchor), width, height, gap, area, Some(center), 56.0);
    let changed = with(|s| {
        let changed = s.last_bounds != (x, y, width, height);
        s.last_bounds = (x, y, width, height);
        changed
    });
    if changed {
        win.set_bounds(x, y, width, height);
    }
}

fn on_anchor() -> bool {
    let anchor = with(|s| s.anchor.clone());
    !anchor.is_empty() && DockWindow::pointer_on(&anchor)
}

fn window() -> Option<Window> {
    if let Some(w) = with(|s| s.window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: (WIDTH + 40.0) as i32,
            height: 520,
            topmost: true,
            tool: true,
            visible: false,
            ..Default::default()
        },
        flyout_view,
    );
    let window = match made {
        Ok(w) => w,
        Err(error) => {
            crate::log::write(format_args!("[system-flyout] {error}"));
            return None;
        }
    };
    window.on_key(|vk| {
        if vk == VK_ESCAPE.0 as u32 {
            close_system_flyout();
        }
    });
    // Light dismiss: the panel is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if active || !system_flyout_open() || on_anchor() {
            return;
        }
        close_system_flyout();
    });
    // The dock takes no activation: a press on it closes the panel here, except on the node that
    // opened it (that click's toggle puts it away).
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !system_flyout_open() {
            return;
        }
        let anchor = with(|s| s.anchor.clone());
        if !anchor.is_empty() && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_system_flyout();
    }));
    with(|s| s.window = Some(window.clone()));
    Some(window)
}

/// What a page reads while it is open (public for the offscreen captures).
pub fn hold_page(page: Page) -> Vec<Unsub> {
    match page {
        Page::Sound => vec![status_poller(), mic_poller(), watch_mixer()],
        Page::Quick => {
            let hold = watch_quick();
            look_again();
            vec![hold]
        }
        Page::Wifi => vec![watch_quick(), watch_wifi()],
    }
}

/// Moves the open flyout to another page (the Wi-Fi list and back), from the same tile.
fn switch_page(page: Page) {
    let old = with(|s| {
        s.page = page;
        std::mem::take(&mut s.holds)
    });
    let holds = hold_page(page);
    with(|s| s.holds = holds);
    for release in old {
        release();
    }
    if let Some(w) = with(|s| s.window.clone()) {
        w.render_now();
    }
}

/// Opens `page` above the dock node `anchor` (its element id), or closes the flyout when it
/// already shows that page from there (the second click on the tile).
pub fn toggle_system_flyout(page: Page, anchor: &str) {
    if with(|s| s.shown && s.page == page && s.anchor == anchor) {
        return close_system_flyout();
    }
    open_system_flyout(page, anchor);
}

pub fn open_system_flyout(page: Page, anchor: &str) {
    let Some(win) = window() else { return };
    hide_tip();
    let old = with(|s| {
        let old = if s.shown && s.page == page {
            Vec::new()
        } else {
            std::mem::take(&mut s.holds)
        };
        s.page = page;
        s.anchor = anchor.to_string();
        old
    });
    // The new page's data first: what both pages read stays held across the switch.
    if with(|s| s.holds.is_empty()) {
        let holds = hold_page(page);
        with(|s| s.holds = holds);
    }
    for release in old {
        release();
    }
    let (cx, cy) = cursor_pos();
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    with(|s| {
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
    });
    // Laid out now, before placing, so it never flashes at the old size.
    win.render_now();
    if let Some(r) = win.rect_of(PANEL_ID) {
        with(|s| s.size = (r.w, r.h));
    }
    with(|s| {
        s.shown = true;
        s.last_bounds = (0, 0, 0, 0);
    });
    place();
    win.show(true);
    win.render_now();
    super::activate_popup(&win);
}

pub fn close_system_flyout() {
    let (win, shown, holds) = with(|s| {
        let shown = std::mem::take(&mut s.shown);
        s.last_bounds = (0, 0, 0, 0);
        s.anchor.clear();
        (s.window.clone(), shown, std::mem::take(&mut s.holds))
    });
    for release in holds {
        release();
    }
    UI.with(|u| u.update_if_changed(|u| *u = Ui::default()));
    if shown && let Some(w) = win {
        w.show(false);
    }
}

pub fn system_flyout_open() -> bool {
    with(|s| s.shown)
}

/// Development captures: the sound page with a device list folded open.
#[cfg(debug_assertions)]
pub fn fold_devices(flow: Option<AudioFlow>) {
    UI.with(|u| u.update(|u| u.devices = flow));
}

/// The page shown, while open.
pub fn system_flyout_page() -> Option<Page> {
    with(|s| s.shown.then_some(s.page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_glyphs() {
        assert_eq!(speaker_glyph(50, true), 0xe74f);
        assert_eq!(speaker_glyph(0, false), 0xe992);
        assert_eq!(speaker_glyph(33, false), 0xe993);
        assert_eq!(speaker_glyph(66, false), 0xe994);
        assert_eq!(speaker_glyph(100, false), 0xe995);
    }
}
