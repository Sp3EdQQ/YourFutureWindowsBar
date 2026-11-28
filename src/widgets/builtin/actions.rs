//! Port of `src/widgets/builtin/actions/` (shared, audio output, microphone, brightness, the shell
//! actions, recycle bin, wallpaper): system actions as the taskbar and Settings perform them.
//!
//! These change real system state (volume, brightness, theme, the Recycle Bin, the wallpaper):
//! tests only cover their pure parts.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::hover_tip::with_hover_tip;
use crate::menu::system_flyout::{Page, open_system_flyout, toggle_system_flyout};
use crate::menu::{Menu, MenuItem, show_dock_menu, update_dock_menu};
use crate::native::desktop::{open_notification_center, open_quick_settings, open_uri, toggle_desktop};
use crate::native::shell_icon::{shell_icon_pixels, system_scale};
use crate::services::actions_state::{
    ACTIONS, Brightness, actions, advance_wallpaper, apply_wallpaper, brightness_poller, change_brightness,
    empty_recycle, format_bytes, mic_poller, picture, recycle, recycle_poller, theme_poller, toggle_keyboard,
    toggle_mic_mute, toggle_theme, wallpaper_choices, wallpaper_poller,
};
use crate::services::hardware_perf::pl_number;
use crate::services::icons::icon_for;
use crate::services::status::{change_volume, status, status_poller, toggle_mute, wheel_volume};
use crate::services::windows::{launch, open_file_location};
use crate::theme::{device_px, ui};
use crate::ui::image::Pixels;
use crate::ui::{El, Fit, Justify, Sides, Style, column, image, pressable, row, text, view};
use crate::util::plural_pl;
use crate::widgets::ui::{Tile, meter, round_button};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

// ---------------------------------------------------------------- shared

/// Segoe Fluent Icons (Segoe MDL2 Assets before Windows 11): the glyphs the taskbar and quick
/// settings draw.
pub const FONT: &str = "Segoe Fluent Icons, Segoe MDL2 Assets";

pub mod g {
    pub const VOLUME_MUTE: u32 = 0xe74f;
    pub const VOLUME: [u32; 4] = [0xe992, 0xe993, 0xe994, 0xe995];
    pub const MIC: u32 = 0xe720;
    pub const MIC_OFF: u32 = 0xec54;
    pub const BRIGHTNESS: u32 = 0xe706;
    pub const DIM: u32 = 0xec8a;
    pub const SUN: u32 = 0xe706;
    pub const MOON: u32 = 0xe708;
    pub const BELL: u32 = 0xea8f;
    pub const DESKTOP: u32 = 0xe7f4;
    pub const KEYBOARD: u32 = 0xe765;
    pub const SNIP: u32 = 0xe8c6;
    pub const RECYCLE: u32 = 0xe74d;
    pub const PHOTO: u32 = 0xeb9f;
    pub const NEXT: u32 = 0xe893;
    pub const MINUS: u32 = 0xe738;
    pub const PLUS: u32 = 0xe710;
    pub const SETTINGS: u32 = 0xe713;
}

/// The default glyph size: 16 px as the taskbar draws its tray glyphs on the 48 px bar, growing
/// with taller bars (19 px at 64) so the glyph keeps its share of the tile, on whole device pixels.
pub fn glyph_size() -> f32 {
    device_px((ui::tile::height() * 0.36).round().max(16.0), false) as f32
}

/// `<Glyph>`: one character of the system icon font.
pub fn glyph(code: u32, size: Option<f32>, color: Option<&str>) -> El {
    let ch = char::from_u32(code).map(String::from).unwrap_or_default();
    let size = size.unwrap_or_else(glyph_size);
    let color = color.unwrap_or(ui::TEXT).to_string();
    text(ch).s(move |s| s.font_size(size).fg(color.as_str()).font(FONT).line_height(1.0))
}

/// Speaker glyph by level, as the taskbar's (Volume0-3, Mute).
pub fn volume_glyph(level: u32, muted: bool) -> u32 {
    if muted {
        g::VOLUME_MUTE
    } else if level == 0 {
        g::VOLUME[0]
    } else if level <= 33 {
        g::VOLUME[1]
    } else if level <= 66 {
        g::VOLUME[2]
    } else {
        g::VOLUME[3]
    }
}

pub fn percent(value: f64, color: Option<&str>) -> El {
    let color = color.unwrap_or(ui::TEXT).to_string();
    text(format!("{}%", crate::util::js_round(value))).s(move |s| {
        s.font_size(ui::tile::lines().primary)
            .weight(600)
            .fg(color.as_str())
            .tabular()
    })
}

/// A menu icon from a glyph code.
pub fn fluent(code: u32) -> String {
    char::from_u32(code).map(String::from).unwrap_or_default()
}

/// A square tile with one glyph: the shape of the taskbar's own single-action buttons.
fn glyph_tile(
    code: u32,
    on_click: impl Fn() + 'static,
    tip_id: String,
    tip: impl Fn() -> Vec<String> + 'static,
    preview: bool,
) -> El {
    let mut tile = Tile::new()
        .width(ui::tile::height() as f32)
        .padding(Sides::all(0.0))
        .style(Style::new().justify(Justify::Center))
        .preview(preview)
        .tip(&tip_id, tip)
        .child(glyph(code, None, None));
    if !preview {
        tile = tile.on_click(on_click);
    }
    tile.build()
}

fn settings_item(label: &str, uri: &'static str) -> MenuItem {
    MenuItem::new(label, move || launch(uri)).icon(&fluent(g::SETTINGS))
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn tip_id(ctx: &Ctx, part: &str) -> String {
    format!("tip:{}:{part}", ctx.instance_id())
}

/// The dock node the sound flyout opens above (and toggles from).
fn sound_anchor(ctx: &Ctx) -> String {
    format!("sound:{}", ctx.instance_id())
}

/// The tile in a node with that id, which the flyout finds whatever form the tile takes.
fn anchored(tile: El, id: &str) -> El {
    view()
        .id(id)
        .s(|s| s.row().align(crate::ui::Align::Center).shrink(0))
        .child(tile)
}

// ---------------------------------------------------------------- audio output

/// Default playback device (the taskbar speaker's IAudioEndpointVolume, read by services::status).
fn audio_output() -> Definition {
    define(
        Meta {
            kind: "actions-audio-output",
            name: "Wyjście audio",
            description: "Głośność domyślnego urządzenia odtwarzania. Kliknięcie otwiera panel dźwięku z mikserem głośności aplikacji.",
            category: Category::Media,
        },
        |ctx| ctx.hold(status_poller()),
        |_, ctx, preview| {
            let s = status();
            let demo = preview && !s.has_audio;
            let level = if demo { 60 } else { s.volume };
            let muted = !demo && s.muted;
            // The taskbar's speaker opens a sound flyout: the dock's own (volume, devices, the
            // per-app mixer) or Windows' quick settings; "mute" keeps the old one-click mute.
            let click = ctx.get_str("click");
            let mute = click == "mute";
            let anchor = sound_anchor(ctx);
            let color = if muted { ui::MUTED } else { ui::TEXT };
            let mut tile = Tile::new()
                .padding(Sides::x(12.0))
                .gap(8)
                .preview(preview)
                .tip(&tip_id(ctx, "audio"), move || {
                    let s = status();
                    let device = if s.audio_device.is_empty() {
                        "Głośniki".to_string()
                    } else {
                        s.audio_device.clone()
                    };
                    vec![
                        if s.muted {
                            format!("{device}: wyciszone")
                        } else {
                            format!("{device}: {}%", s.volume)
                        },
                        if click == "flyout" {
                            "Kliknij lub przewiń, aby dostosować głośność".into()
                        } else if !mute {
                            "Kliknij, aby otworzyć mikser głośności".into()
                        } else if s.muted {
                            "Kliknij, aby wyłączyć wyciszenie".into()
                        } else {
                            "Kliknij, aby wyciszyć".into()
                        },
                    ]
                })
                .child(glyph(volume_glyph(level, muted), None, Some(color)));
            if !preview {
                tile = match ctx.get_str("click").as_str() {
                    "mute" => tile.on_click(toggle_mute),
                    "flyout" => tile.on_click(open_quick_settings),
                    _ => {
                        let anchor = anchor.clone();
                        tile.on_click(move || toggle_system_flyout(Page::Sound, &anchor))
                    }
                };
            }
            if ctx.get_bool("showMeter") {
                let value = if muted { 0.0 } else { level as f64 / 100.0 };
                tile = tile.child(meter(value, 48.0, Some(ui::BLUE), None));
            }
            let tile = anchored(
                tile.child(
                    row()
                        .s(|s| s.w(34).justify(Justify::End))
                        .child(percent(level as f64, Some(color))),
                )
                .build(),
                &anchor,
            );
            // The wheel turns the volume, as over the taskbar's speaker.
            if preview { tile } else { tile.on_wheel(wheel_volume) }
        },
    )
    .config(|| obj(json!({ "showMeter": true, "click": "mixer" })))
    .settings(vec![
        Setting::toggle("showMeter", "Pokazuj pasek głośności"),
        Setting::choice(
            "click",
            "Po kliknięciu",
            &[
                ("mixer", "Panel dźwięku z mikserem"),
                ("flyout", "Szybkie ustawienia Windows"),
                ("mute", "Wycisz lub włącz dźwięk"),
            ],
        ),
    ])
    .hidden(|_: &(), _| !status().has_audio)
    .menu(|_: &(), ctx| {
        let s = status();
        let volume = s.volume as f64;
        let anchor = sound_anchor(ctx);
        let steps = [0u32, 25, 50, 75, 100]
            .into_iter()
            .map(|v| {
                MenuItem::new(&format!("Głośność {v}%"), move || change_volume(v as f64))
                    .icon(&fluent(volume_glyph(v, false)))
            })
            .collect();
        vec![
            vec![
                MenuItem::new(if s.muted { "Wyłącz wyciszenie" } else { "Wycisz" }, toggle_mute).icon(&fluent(
                    if s.muted { g::VOLUME[3] } else { g::VOLUME_MUTE },
                )),
                MenuItem::new("Zwiększ o 10%", move || change_volume(volume + 10.0)).icon(&fluent(g::PLUS)),
                MenuItem::new("Zmniejsz o 10%", move || change_volume(volume - 10.0)).icon(&fluent(g::MINUS)),
            ],
            steps,
            vec![
                MenuItem::new("Otwórz mikser głośności", move || open_system_flyout(Page::Sound, &anchor))
                    .icon(&fluent(g::VOLUME[3])),
                settings_item("Ustawienia dźwięku", "ms-settings:sound"),
                settings_item("Mikser głośności w Ustawieniach", "ms-settings:apps-volume"),
            ],
        ]
    })
}

// ---------------------------------------------------------------- brightness

const BRIGHTNESS_STEP: f64 = 10.0;

/// Laptop panel brightness (display IOCTL) or, on desktops, the primary monitor's over DDC/CI.
fn brightness() -> Definition {
    define(
        Meta {
            kind: "actions-brightness",
            name: "Jasność",
            description: "Jasność ekranu laptopa lub monitora (DDC/CI). Znika, gdy ekranu nie da się regulować.",
            category: Category::System,
        },
        |ctx| ctx.hold(brightness_poller()),
        |_, ctx, preview| {
            let a = actions();
            let demo = preview && !matches!(a.brightness_source, Brightness::Panel | Brightness::Ddc);
            let level = if demo { 70 } else { a.brightness };
            let size = ui::tile::control() as f32;
            let step = move |delta: f64| {
                move || {
                    if !preview {
                        change_brightness(actions().brightness as f64 + delta);
                    }
                }
            };
            Tile::new()
                .padding(Sides::x(6.0))
                .gap(6)
                .preview(preview)
                .tip(&tip_id(ctx, "brightness"), || {
                    let a = actions();
                    vec![
                        format!("Jasność: {}%", a.brightness),
                        if a.brightness_source == Brightness::Ddc {
                            "Monitor (DDC/CI)".into()
                        } else {
                            "Wbudowany ekran".into()
                        },
                    ]
                })
                .child(round_button(
                    Some(size),
                    None,
                    step(-BRIGHTNESS_STEP),
                    glyph(g::MINUS, Some(12.0), None),
                ))
                .child(glyph(g::BRIGHTNESS, Some(15.0), None))
                .child(percent(level as f64, None))
                .child(round_button(
                    Some(size),
                    None,
                    step(BRIGHTNESS_STEP),
                    glyph(g::PLUS, Some(12.0), None),
                ))
                .build()
        },
    )
    .hidden(|_: &(), _| actions().brightness_source == Brightness::None)
    .menu(|_: &(), _| {
        vec![
            [0u32, 25, 50, 75, 100]
                .into_iter()
                .map(|v| {
                    MenuItem::new(&format!("Jasność {v}%"), move || change_brightness(v as f64))
                        .icon(&fluent(g::BRIGHTNESS))
                })
                .collect(),
            vec![settings_item("Ustawienia ekranu", "ms-settings:display")],
        ]
    })
}

// ---------------------------------------------------------------- microphone

/// Mute of the default microphone (capture endpoint) and, next to it, of the speakers.
fn microphone() -> Definition {
    define(
        Meta {
            kind: "actions-microphone",
            name: "Mikrofon",
            description: "Wycisza domyślny mikrofon jednym kliknięciem, z przyciskiem obok do wyciszania dźwięku.",
            category: Category::Media,
        },
        |ctx| {
            ctx.hold(mic_poller());
            ctx.hold(status_poller());
        },
        |_, ctx, preview| {
            let a = actions();
            let s = status();
            let demo = preview && !a.has_mic;
            let mic_muted = !demo && a.mic_muted;
            let size = ui::tile::control() as f32;
            let mic = round_button(
                Some(size),
                Some(if mic_muted { ui::DANGER } else { "rgba(var(--ink),0.1)" }),
                move || {
                    if !preview {
                        toggle_mic_mute();
                    }
                },
                glyph(if mic_muted { g::MIC_OFF } else { g::MIC }, Some(15.0), None),
            );
            let mic_tip: Rc<dyn Fn() -> Vec<String>> = Rc::new(|| {
                let a = actions();
                let device = if a.mic_device.is_empty() {
                    "Mikrofon".to_string()
                } else {
                    a.mic_device
                };
                vec![format!(
                    "{device}: {}",
                    if a.mic_muted { "wyciszony" } else { "aktywny" }
                )]
            });
            let mut tile = Tile::new()
                .padding(Sides::x(6.0))
                .gap(6)
                .preview(preview)
                .child(with_hover_tip(mic, &tip_id(ctx, "mic"), mic_tip, preview, false));
            if ctx.get_bool("speakerButton") {
                let mut speaker = round_button(
                    Some(size),
                    Some(if s.muted && !preview {
                        ui::DANGER
                    } else {
                        "rgba(var(--ink),0.1)"
                    }),
                    move || {
                        if !preview {
                            toggle_mute();
                        }
                    },
                    glyph(
                        volume_glyph(if preview { 60 } else { s.volume }, !preview && s.muted),
                        Some(15.0),
                        None,
                    ),
                );
                if !preview {
                    speaker = speaker.on_wheel(wheel_volume);
                }
                let speaker_tip: Rc<dyn Fn() -> Vec<String>> = Rc::new(|| {
                    vec![
                        if status().muted {
                            "Włącz dźwięk"
                        } else {
                            "Wycisz dźwięk"
                        }
                        .into(),
                    ]
                });
                tile = tile.child(with_hover_tip(
                    speaker,
                    &tip_id(ctx, "speaker"),
                    speaker_tip,
                    preview,
                    false,
                ));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "speakerButton": true })))
    .settings(vec![Setting::toggle("speakerButton", "Przycisk wyciszania dźwięku")])
    .hidden(|_: &(), _| !actions().has_mic)
    .menu(|_: &(), _| {
        let a = actions();
        let s = status();
        vec![
            vec![
                MenuItem::new(
                    if a.mic_muted {
                        "Włącz mikrofon"
                    } else {
                        "Wycisz mikrofon"
                    },
                    toggle_mic_mute,
                )
                .icon(&fluent(if a.mic_muted { g::MIC } else { g::MIC_OFF })),
                MenuItem::new(if s.muted { "Włącz dźwięk" } else { "Wycisz dźwięk" }, toggle_mute)
                    .icon(&fluent(volume_glyph(s.volume, !s.muted))),
            ],
            vec![
                settings_item("Ustawienia mikrofonu", "ms-settings:sound"),
                settings_item("Prywatność mikrofonu", "ms-settings:privacy-microphone"),
            ],
        ]
    })
}

// ---------------------------------------------------------------- recycle bin

const RECYCLE_FOLDER: &str = "shell:RecycleBinFolder";

/// The bin's icons by pixel size and state (None: the shell had none).
type BinIcons = HashMap<(u32, bool), Option<Rc<Pixels>>>;

thread_local! {
    static BIN_ICONS: RefCell<BinIcons> = RefCell::new(HashMap::new());
}

/// The Recycle Bin's own shell icon (empty or full, as the desktop shows it) at the drawn pixel
/// size. The shell's icon reflects the bin's state itself; the key only forces a re-read when it
/// flips.
fn bin_icon(size: f32, full: bool) -> Option<Rc<Pixels>> {
    let px = crate::util::js_round(size as f64 * system_scale()) as u32;
    BIN_ICONS.with(|icons| {
        icons
            .borrow_mut()
            .entry((px, full))
            .or_insert_with(|| {
                shell_icon_pixels(RECYCLE_FOLDER, px).map(|p| Rc::new(Pixels::new(p.width, p.height, p.rgba)))
            })
            .clone()
    })
}

/// "1 element", "3 elementy", "12 elementów".
fn item_count(n: f64) -> String {
    let k = n.max(0.0) as usize;
    format!(
        "{} {}",
        pl_number(n, 0),
        plural_pl(k, "element", "elementy", "elementów")
    )
}

fn recycle_bin() -> Definition {
    define(
        Meta {
            kind: "actions-recycle-bin",
            name: "Kosz",
            description: "Elementy i miejsce zajęte w Koszu. Kliknięcie otwiera Kosz, upuszczone pliki trafiają do niego (z możliwością cofnięcia); menu go opróżnia.",
            category: Category::Apps,
        },
        |ctx| ctx.hold(recycle_poller()),
        |_, ctx, preview| {
            let a = actions();
            let demo = preview && a.recycle_items == 0.0;
            let items = if demo { 12.0 } else { a.recycle_items };
            let bytes = if demo { 48_300_000.0 } else { a.recycle_bytes };
            let size = device_px((ui::tile::height() - 14.0).min(28.0), true) as f32;
            let lines = ui::tile::lines();
            let details = ctx.get_bool("showDetails");
            let icon = match bin_icon(size, items > 0.0) {
                Some(px) => image(px, size, size, Fit::Contain).s(|s| s.radius(0)),
                None => glyph(g::RECYCLE, None, None),
            };
            let mut tile = Tile::new()
                .padding(Sides::x(8.0).right(if details { 12.0 } else { 8.0 }))
                .preview(preview)
                .tip(&tip_id(ctx, "bin"), || {
                    let a = actions();
                    vec![
                        "Kosz".into(),
                        if a.recycle_items > 0.0 {
                            format!("{} · {}", item_count(a.recycle_items), format_bytes(a.recycle_bytes))
                        } else {
                            "Pusty".into()
                        },
                    ]
                })
                .child(icon);
            if !preview {
                tile = tile.on_click(|| launch(RECYCLE_FOLDER));
            }
            if details {
                let mut col = column().s(|s| s.gap(lines.gap)).child(
                    text(if items > 0.0 { item_count(items) } else { "Pusty".into() }).s(|s| {
                        s.font_size(lines.primary)
                            .weight(600)
                            .fg(ui::TEXT)
                            .tabular()
                            .line_height(lines.line_height)
                    }),
                );
                if items > 0.0 {
                    col = col.child(text(format_bytes(bytes)).s(|s| {
                        s.font_size(lines.secondary)
                            .fg(ui::MUTED)
                            .tabular()
                            .line_height(lines.line_height)
                    }));
                }
                tile = tile.child(col);
            }
            if preview {
                return tile.build();
            }
            // Files dropped on the bin go into it, with undo (Ctrl+Z in Explorer).
            tile.build().on_file_drop(|e| {
                let paths = e.paths;
                // After the engine's own Drop has returned to the drag source (Explorer).
                crate::rt::set_timeout(0, move || recycle(paths));
            })
        },
    )
    .config(|| obj(json!({ "showDetails": true })))
    .settings(vec![Setting::toggle("showDetails", "Pokazuj liczbę i rozmiar")])
    .menu(|_: &(), _| {
        let mut sections = vec![vec![
            MenuItem::new("Otwórz Kosz", || launch(RECYCLE_FOLDER)).icon(&fluent(g::RECYCLE)),
        ]];
        if actions().recycle_items > 0.0 {
            sections.push(vec![
                MenuItem::new("Opróżnij Kosz", empty_recycle)
                    .icon(&fluent(g::RECYCLE))
                    .danger(),
            ]);
        }
        sections
    })
}

// ---------------------------------------------------------------- shell actions

/// Light/dark mode, written and announced as Settings > Personalization > Colors does.
fn theme() -> Definition {
    define(
        Meta {
            kind: "actions-theme",
            name: "Tryb jasny/ciemny",
            description: "Przełącza system Windows i aplikacje między trybem jasnym a ciemnym.",
            category: Category::System,
        },
        |ctx| ctx.hold(theme_poller()),
        |_, ctx, preview| {
            let light = actions().light_theme;
            glyph_tile(
                if light { g::SUN } else { g::MOON },
                toggle_theme,
                tip_id(ctx, "theme"),
                || {
                    vec![
                        if actions().light_theme {
                            "Tryb jasny"
                        } else {
                            "Tryb ciemny"
                        }
                        .into(),
                        "Kliknij, aby przełączyć".into(),
                    ]
                },
                preview,
            )
        },
    )
    .menu(|_: &(), _| {
        let light = actions().light_theme;
        vec![
            vec![
                MenuItem::new(
                    if light {
                        "Użyj trybu ciemnego"
                    } else {
                        "Użyj trybu jasnego"
                    },
                    toggle_theme,
                )
                .icon(&fluent(if light { g::MOON } else { g::SUN })),
            ],
            vec![
                settings_item("Kolory", "ms-settings:colors"),
                settings_item("Personalizacja", "ms-settings:personalization"),
            ],
        ]
    })
}

/// The notification centre, as the taskbar clock's click (ms-actioncenter:).
fn notifications() -> Definition {
    define(
        Meta {
            kind: "actions-notifications",
            name: "Powiadomienia",
            description: "Otwiera centrum powiadomień i kalendarz.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            glyph_tile(
                g::BELL,
                open_notification_center,
                tip_id(ctx, "bell"),
                || vec!["Powiadomienia".into()],
                preview,
            )
        },
    )
    .menu(|_: &(), _| {
        vec![vec![settings_item(
            "Ustawienia powiadomień",
            "ms-settings:notifications",
        )]]
    })
}

/// "Pokaż pulpit": Explorer's own command (toggle_desktop).
fn show_desktop() -> Definition {
    define(
        Meta {
            kind: "actions-show-desktop",
            name: "Pokaż pulpit",
            description: "Minimalizuje wszystko i pokazuje pulpit; kolejne kliknięcie przywraca okna.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            glyph_tile(
                g::DESKTOP,
                || {
                    toggle_desktop();
                },
                tip_id(ctx, "desktop"),
                || vec!["Pokaż pulpit".into()],
                preview,
            )
        },
    )
}

/// The taskbar's touch keyboard button (ITipInvocation::Toggle).
fn keyboard() -> Definition {
    define(
        Meta {
            kind: "actions-touch-keyboard",
            name: "Klawiatura dotykowa",
            description: "Pokazuje lub ukrywa klawiaturę dotykową, jak przycisk na pasku zadań.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            glyph_tile(
                g::KEYBOARD,
                toggle_keyboard,
                tip_id(ctx, "keyboard"),
                || vec!["Klawiatura dotykowa".into()],
                preview,
            )
        },
    )
    .menu(|_: &(), _| vec![vec![settings_item("Ustawienia pisania", "ms-settings:typing")]])
}

/// The snipping overlay (ms-screenclip:, what Win+Shift+S opens).
fn screenshot() -> Definition {
    define(
        Meta {
            kind: "actions-screenshot",
            name: "Zrzut ekranu",
            description: "Otwiera wycinanie ekranu Narzędzia Wycinanie.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            glyph_tile(
                g::SNIP,
                || {
                    open_uri("ms-screenclip:", None, "open");
                },
                tip_id(ctx, "snip"),
                || vec!["Wytnij ekran".into()],
                preview,
            )
        },
    )
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Otwórz Narzędzie Wycinanie", || launch("ms-screensketch:")).icon(&fluent(g::SNIP)),
        ]]
    })
}

// ---------------------------------------------------------------- custom action

/// What a "Własna akcja" tile does: a function of the dock's, or something opened through the shell.
#[derive(Clone, Copy)]
enum Run {
    Call(fn()),
    Open(&'static str),
}

/// One of the ready actions the tile can be set to.
struct Preset {
    id: &'static str,
    label: &'static str,
    glyph: u32,
    run: Run,
}

/// The "action" value that runs the user's own command instead of a preset.
const CUSTOM: &str = "custom";
/// The tile's glyph for a command whose program has no icon of its own (a URI, a bare name).
const COMMAND_GLYPH: u32 = 0xe8a7;
const FOLDER_GLYPH: u32 = 0xe838;

/// Win+V: the clipboard history opens over the app in front (the dock never takes focus), so a
/// pick is pasted into it.
fn clipboard_history() {
    use crate::native::win32::{tap_keys, vk};
    tap_keys(&[vk::LWIN, b'V']);
}

const PRESETS: &[Preset] = &[
    Preset {
        id: "lock",
        label: "Zablokuj komputer",
        glyph: 0xe72e,
        run: Run::Call(crate::native::desktop::lock),
    },
    Preset {
        id: "sleep",
        label: "Uśpij",
        glyph: g::MOON,
        run: Run::Call(crate::native::desktop::sleep),
    },
    Preset {
        id: "task-manager",
        label: "Menedżer zadań",
        glyph: 0xe9d9,
        run: Run::Open("taskmgr.exe"),
    },
    Preset {
        id: "explorer",
        label: "Eksplorator plików",
        glyph: 0xec50,
        run: Run::Open("explorer.exe"),
    },
    Preset {
        id: "downloads",
        label: "Pobrane",
        glyph: 0xe896,
        run: Run::Open("shell:Downloads"),
    },
    Preset {
        id: "terminal",
        label: "Terminal",
        glyph: 0xe756,
        run: Run::Open("wt.exe"),
    },
    Preset {
        id: "calculator",
        label: "Kalkulator",
        glyph: 0xe8ef,
        run: Run::Open("calculator:"),
    },
    Preset {
        id: "clipboard",
        label: "Historia schowka",
        glyph: 0xe77f,
        run: Run::Call(clipboard_history),
    },
    Preset {
        id: "run",
        label: "Uruchom (Win+R)",
        glyph: 0xe768,
        run: Run::Call(crate::native::desktop::open_run_dialog),
    },
    Preset {
        id: "settings",
        label: "Ustawienia",
        glyph: g::SETTINGS,
        run: Run::Open("ms-settings:"),
    },
];

/// `"C:\Program Files\App\app.exe" --flag`, `wt.exe -p PowerShell`, `C:\Program Files\App\app.exe
/// --flag`: the program and its command line. An unquoted path with spaces ends at the first space
/// after which the path exists, as CreateProcess reads one; otherwise at the first space.
fn split_command(command: &str) -> (String, String) {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return match rest.find('"') {
            Some(end) => (rest[..end].to_string(), rest[end + 1..].trim().to_string()),
            None => (rest.to_string(), String::new()),
        };
    }
    if std::path::Path::new(command).exists() {
        return (command.to_string(), String::new());
    }
    let spaces: Vec<usize> = command.match_indices(char::is_whitespace).map(|(i, _)| i).collect();
    let at = spaces
        .iter()
        .copied()
        .find(|&i| std::path::Path::new(&command[..i]).exists())
        .or(spaces.first().copied());
    match at {
        Some(i) => (command[..i].to_string(), command[i..].trim().to_string()),
        None => (command.to_string(), String::new()),
    }
}

/// A bare program name ("wt.exe", "code") found on PATH, for its icon.
fn on_path(program: &str) -> Option<String> {
    if program.is_empty() || program.contains(['\\', '/', ':']) {
        return None;
    }
    let has_ext = std::path::Path::new(program).extension().is_some();
    let names: Vec<String> = if has_ext {
        vec![program.to_string()]
    } else {
        [".exe", ".cmd", ".bat"]
            .iter()
            .map(|e| format!("{program}{e}"))
            .collect()
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

/// The name a command goes by when it has none: the program without ".exe"/".lnk", or a web
/// address's host.
fn command_name(command: &str) -> String {
    let (program, _) = split_command(command);
    if let Some((_, rest)) = program.split_once("://") {
        let host = rest.split('/').next().unwrap_or(rest);
        return if host.is_empty() {
            program.clone()
        } else {
            host.to_string()
        };
    }
    let name = file_name(program.trim_end_matches(['\\', '/']));
    let lower = name.to_ascii_lowercase();
    let name = if lower.ends_with(".exe") || lower.ends_with(".lnk") {
        &name[..name.len() - 4]
    } else {
        name
    };
    if name.is_empty() {
        program.clone()
    } else {
        name.to_string()
    }
}

/// The action an instance is set to.
#[derive(Clone)]
enum Chosen {
    Preset(&'static Preset),
    Command { name: String, command: String },
}

fn chosen(ctx: &Ctx) -> Chosen {
    let action = ctx.get_str("action");
    if action == CUSTOM {
        let command = ctx.get_str("command").trim().to_string();
        let name = ctx.get_str("name").trim().to_string();
        let name = if !name.is_empty() {
            name
        } else if command.is_empty() {
            "Własne polecenie".into()
        } else {
            command_name(&command)
        };
        return Chosen::Command { name, command };
    }
    Chosen::Preset(PRESETS.iter().find(|p| p.id == action).unwrap_or(&PRESETS[0]))
}

impl Chosen {
    fn name(&self) -> String {
        match self {
            Chosen::Preset(p) => p.label.into(),
            Chosen::Command { name, .. } => name.clone(),
        }
    }

    fn glyph(&self) -> u32 {
        match self {
            Chosen::Preset(p) => p.glyph,
            Chosen::Command { .. } => COMMAND_GLYPH,
        }
    }

    /// The command's program, as a file whose icon the shell can draw.
    fn program(&self) -> Option<String> {
        let Chosen::Command { command, .. } = self else {
            return None;
        };
        let (program, _) = split_command(command);
        if std::path::Path::new(&program).exists() {
            Some(program)
        } else {
            on_path(&program)
        }
    }

    /// The program's own icon (cached by `icon_for`).
    fn picture(&self, size: f32) -> Option<Rc<Pixels>> {
        icon_for(&self.program()?, size)
    }

    fn tip(&self) -> Vec<String> {
        match self {
            Chosen::Preset(p) => vec![p.label.into()],
            Chosen::Command { command, .. } if command.is_empty() => {
                vec!["Własna akcja".into(), "Kliknij, aby ustawić polecenie".into()]
            }
            Chosen::Command { name, command } if name == command => vec![name.clone()],
            Chosen::Command { name, command } => vec![name.clone(), command.clone()],
        }
    }

    fn run(&self, instance_id: &str) {
        match self {
            Chosen::Preset(p) => match p.run {
                Run::Call(f) => f(),
                Run::Open(uri) => launch(uri),
            },
            Chosen::Command { command, .. } if command.is_empty() => crate::dock::open_widget_settings(instance_id),
            Chosen::Command { command, .. } => {
                let (program, args) = split_command(command);
                crate::native::shell::launch_with_args(&program, &args);
            }
        }
    }
}

/// One tile with the action the user picks: a ready one (lock, sleep, Task Manager, a terminal,
/// the clipboard history…) or their own program, file, folder or address.
fn custom_action() -> Definition {
    let mut options: Vec<(&str, &str)> = PRESETS.iter().map(|p| (p.id, p.label)).collect();
    options.push((CUSTOM, "Własne polecenie…"));
    let custom = |c: &Map<String, Value>| c.get("action").and_then(Value::as_str) == Some(CUSTOM);
    define(
        Meta {
            kind: "actions-custom",
            name: "Własna akcja",
            description: "Kafelek z akcją, którą wybierzesz: blokada, uśpienie, Menedżer zadań, terminal, historia schowka… albo Twój program, plik, folder lub adres.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            let action = chosen(ctx);
            let label = ctx.get_bool("showLabel");
            let size = device_px((ui::tile::height() * 0.5).round().clamp(20.0, 32.0), true) as f32;
            let icon = match action.picture(size) {
                Some(px) => image(px, size, size, Fit::Contain).s(|s| s.radius(0)),
                None => glyph(action.glyph(), None, None),
            };
            let tip = {
                let a = action.clone();
                move || a.tip()
            };
            let mut tile = Tile::new().preview(preview).tip(&tip_id(ctx, "custom"), tip);
            tile = if label {
                tile.padding(Sides::x(10.0).right(12.0)).gap(8)
            } else {
                tile.width(ui::tile::height() as f32)
                    .padding(Sides::all(0.0))
                    .style(Style::new().justify(Justify::Center))
            };
            tile = tile.child(icon);
            if label {
                tile = tile.child(text(action.name()).s(|s| {
                    s.font_size(ui::tile::lines().primary)
                        .weight(600)
                        .fg(ui::TEXT)
                        .max_w(180)
                        .nowrap()
                        .clip()
                        .ellipsis()
                }));
            }
            if !preview {
                let id = ctx.instance_id().to_string();
                tile = tile.on_click(move || action.run(&id));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "action": "lock", "command": "", "name": "", "showLabel": false })))
    .settings(vec![
        Setting::choice("action", "Akcja", &options),
        Setting::text(
            "command",
            "Polecenie",
            "C:\\Narzędzia\\program.exe, https://…, shell:Downloads",
            false,
        )
        .describe("Program, plik, folder lub adres. Argumenty po spacji; ścieżkę ze spacjami możesz wziąć w cudzysłów.")
        .when(custom),
        Setting::text("name", "Nazwa", "Jak w podpowiedzi i obok ikony", false).when(custom),
        Setting::toggle("showLabel", "Pokazuj nazwę"),
    ])
    .menu(|_: &(), ctx| {
        let action = chosen(ctx);
        let id = ctx.instance_id().to_string();
        let item = {
            let a = action.clone();
            MenuItem::new(&action.name(), move || a.run(&id))
        };
        let item = match action.picture(16.0) {
            Some(px) => item.image(Some(px)),
            None => item.icon(&fluent(action.glyph())),
        };
        let mut sections = vec![vec![item]];
        if let Some(program) = action.program() {
            sections.push(vec![
                MenuItem::new("Otwórz lokalizację pliku", move || open_file_location(&program))
                    .icon(&fluent(FOLDER_GLYPH)),
            ]);
        }
        sections
    })
}

// ---------------------------------------------------------------- wallpaper

const GALLERY_ID: &str = "actions-wallpaper-gallery";
/// The menu draws its pictures at 20 px: decoded with room for scaled screens.
const THUMB_PX: u32 = 64;

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn pick(path: &str) -> MenuItem {
    let p = path.to_string();
    let item = MenuItem::new(file_name(path), move || apply_wallpaper(&p));
    // Decoded off the UI thread: the open gallery is rebuilt as each picture arrives.
    match picture(path, THUMB_PX, || update_dock_menu(GALLERY_ID, Some(gallery_menu()))) {
        Some(px) => item.image(Some(px)),
        None => item.icon(&fluent(g::PHOTO)),
    }
}

fn gallery_menu() -> Menu {
    let choices = wallpaper_choices();
    let sections: Vec<Vec<MenuItem>> = [&choices.system, &choices.user]
        .into_iter()
        .map(|list| list.iter().map(|p| pick(p)).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    Menu {
        title: "Tło pulpitu".into(),
        sections,
        grid: true,
        id: Some(GALLERY_ID.into()),
        ..Default::default()
    }
}

/// Windows' wallpapers and the user's Pictures, as a grid; a click sets one on every monitor.
fn open_gallery() {
    let menu = gallery_menu();
    if menu.sections.is_empty() {
        launch("ms-settings:personalization-background");
        return;
    }
    show_dock_menu(menu);
}

fn wallpaper() -> Definition {
    define(
        Meta {
            kind: "actions-wallpaper",
            name: "Tło pulpitu",
            description: "Pokazuje bieżące tło pulpitu i zmienia je na jedno z teł systemu Windows lub z folderu Obrazy.",
            category: Category::Apps,
        },
        |ctx| ctx.hold(wallpaper_poller()),
        |_, ctx, preview| {
            let a = actions();
            let h = device_px(ui::tile::height() - 10.0, true) as f32;
            let w = device_px(h as f64 * 1.6, true) as f32;
            let max = (w as f64 * system_scale()).ceil() as u32;
            let mut frame = pressable().s(|s| {
                s.w(w)
                    .h(h)
                    .radius(8)
                    .clip()
                    .bg("rgba(var(--ink),0.1)")
                    .cursor(if preview {
                        crate::ui::Cursor::Default
                    } else {
                        crate::ui::Cursor::Pointer
                    })
            });
            if !preview {
                frame = frame.on_click(open_gallery);
            }
            if let Some(px) = picture(&a.wallpaper, max, crate::ui::window::invalidate_all) {
                frame = frame.child(image(px, w, h, Fit::Cover));
            }
            let frame_tip: Rc<dyn Fn() -> Vec<String>> = Rc::new(|| {
                let a = ACTIONS.with(|s| s.get().wallpaper.clone());
                let name = file_name(&a);
                vec![
                    "Tło pulpitu".into(),
                    if name.is_empty() { "Jednolity kolor".into() } else { name.to_string() },
                ]
            });
            let mut tile = Tile::new()
                .padding(Sides::x(5.0).right(if a.slideshow { 6.0 } else { 5.0 }))
                .gap(6)
                .preview(preview)
                .child(with_hover_tip(
                    frame,
                    &tip_id(ctx, "wallpaper"),
                    frame_tip,
                    preview,
                    false,
                ));
            if a.slideshow {
                tile = tile.child(round_button(
                    Some(ui::tile::control() as f32),
                    None,
                    move || {
                        if !preview {
                            advance_wallpaper();
                        }
                    },
                    glyph(g::NEXT, Some(13.0), None),
                ));
            }
            tile.build()
        },
    )
    .menu(|_: &(), _| {
        let mut first = vec![MenuItem::new("Wybierz tło pulpitu", open_gallery).icon(&fluent(g::PHOTO))];
        if actions().slideshow {
            first.push(MenuItem::new("Następne tło pulpitu", advance_wallpaper).icon(&fluent(g::NEXT)));
        }
        vec![
            first,
            vec![settings_item("Personalizuj tło", "ms-settings:personalization-background")],
        ]
    })
}

/// The actions widgets, in the original's order (`actions/index.ts`).
pub fn definitions() -> Vec<Definition> {
    vec![
        audio_output(),
        microphone(),
        brightness(),
        theme(),
        notifications(),
        show_desktop(),
        keyboard(),
        screenshot(),
        custom_action(),
        recycle_bin(),
        wallpaper(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_and_counts() {
        assert_eq!(volume_glyph(50, true), g::VOLUME_MUTE);
        assert_eq!(volume_glyph(0, false), g::VOLUME[0]);
        assert_eq!(volume_glyph(33, false), g::VOLUME[1]);
        assert_eq!(volume_glyph(66, false), g::VOLUME[2]);
        assert_eq!(volume_glyph(67, false), g::VOLUME[3]);
        assert_eq!(item_count(1.0), "1 element");
        assert_eq!(item_count(3.0), "3 elementy");
        assert_eq!(item_count(12.0), "12 elementów");
        assert_eq!(item_count(12345.0), "12\u{a0}345 elementów");
        assert_eq!(file_name("C:\\Windows\\Web\\img0.jpg"), "img0.jpg");
    }

    #[test]
    fn custom_commands() {
        let split = split_command;
        assert_eq!(
            split("\"C:\\Program Files\\App\\app.exe\" --flag x"),
            ("C:\\Program Files\\App\\app.exe".into(), "--flag x".into())
        );
        assert_eq!(split("wt.exe -p PowerShell"), ("wt.exe".into(), "-p PowerShell".into()));
        assert_eq!(
            split("  https://github.com  "),
            ("https://github.com".into(), String::new())
        );
        // An unquoted path with spaces ends where an existing path does.
        assert_eq!(
            split("C:\\Program Files\\Common Files --x"),
            ("C:\\Program Files\\Common Files".into(), "--x".into())
        );
        assert_eq!(command_name("C:\\Tools\\App.EXE --x"), "App");
        assert_eq!(command_name("\"C:\\Tools\\My App.lnk\" -x"), "My App");
        assert_eq!(command_name("https://github.com/anthropics"), "github.com");
        assert_eq!(command_name("ms-settings:display"), "ms-settings:display");
        assert_eq!(command_name("D:\\Docs\\"), "Docs");
        assert_eq!(command_name("D:\\"), "D:");
        assert!(PRESETS.iter().all(|p| p.id != CUSTOM));
    }
}
