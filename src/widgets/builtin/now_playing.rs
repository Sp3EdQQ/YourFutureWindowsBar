//! Port of `src/widgets/builtin/now-playing.tsx`: the music of any player (Spotify, a browser,
//! Apple Music) with its controls, from the media sessions Windows knows.
//! Resting the pointer on it opens the media flyout (menu/media_flyout.rs).

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::menu::media_flyout::{disabled_track, hide_media_flyout, media_hover, player_volume_note, volume_glyph};
use crate::services::audio_mixer::{
    PlayerVolume, player_volume, set_player_volume, toggle_player_mute, watch_player_slow,
};
use crate::services::media::{
    MEDIA_CLOCK, media, media_position, next_track, open_player, play_pause, player_icon, previous_track,
    select_source, source_name, use_media,
};
use crate::services::status::{WHEEL_STEP, status, status_poller, toggle_mute, wheel_steps};
use crate::services::windows::launch;
use crate::theme::{device_px, ui};
use crate::ui::controls::slider;
use crate::ui::{Align, El, Fit, Justify, Length, Sides, column, image, pressable, row, text, view};
use crate::util::Unsub;
use crate::widgets::ui::{Tile, glyphs, round_button};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// Room for the two lines of text, per size; "normal" is the tile's original width.
fn text_width(size: &str) -> f32 {
    match size {
        "compact" => 100.0,
        "wide" => 210.0,
        _ => 136.0,
    }
}

/// The tile's control size, like the media buttons beside it, so all of them line up.
fn art_size() -> f32 {
    ui::tile::control() as f32
}

/// Side padding equal to the space above and below the controls, so art and buttons sit evenly.
fn inset() -> f32 {
    ((ui::tile::height() - ui::tile::control()) / 2.0) as f32
}

fn art() -> El {
    let size = art_size();
    let m = media();
    if let Some(a) = m.art {
        return image(a.0, size, size, Fit::Cover).s(|s| s.radius(9).shrink(0));
    }
    // The player's own icon, as the Windows media flyout shows when a track has no artwork.
    if let Some(icon) = player_icon(&m.app, 28.0) {
        let inner = (size * 0.74).round();
        return view()
            .s(|s| {
                s.w(size)
                    .h(size)
                    .radius(9)
                    .shrink(0)
                    .bg(ui::tile::HOVER)
                    .align(Align::Center)
                    .justify(Justify::Center)
            })
            .child(image(icon, inner, inner, Fit::Contain).s(|s| s.radius(0)));
    }
    view()
        .s(|s| {
            s.w(size)
                .h(size)
                .radius(9)
                .shrink(0)
                .bg_css("linear-gradient(140deg, #ff4f7a, #7b2ff7)")
                .align(Align::Center)
                .justify(Justify::Center)
                .row()
                .gap(2)
        })
        .children([10, 18, 13, 20, 9].map(|h| view().s(move |s| s.w(2).h(h).radius(1).bg("rgba(var(--ink),0.85)"))))
}

fn second_line(kind: &str) -> String {
    let m = media();
    if !(m.active && !m.title.is_empty()) {
        return "Otwórz odtwarzacz".into();
    }
    let app = if m.app.is_empty() {
        String::new()
    } else {
        source_name(&m.app)
    };
    let first = |options: [&String; 3]| options.into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default();
    match kind {
        "album" => first([&m.album, &m.artist, &app]),
        "app" => first([&app, &m.artist, &String::new()]),
        _ => first([&m.artist, &app, &String::new()]),
    }
}

fn default_config() -> Map<String, Value> {
    json!({
        "hideWhenIdle": true, "hideWhenPaused": false, "showProgress": true, "showControls": true,
        "controlSet": "full", "showArt": true, "size": "normal", "secondLine": "artist",
        "clickAction": "open", "hoverFlyout": true, "flyoutVolume": true, "tileVolume": false
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn settings() -> Vec<Setting> {
    let on = |c: &Map<String, Value>, k: &str| c.get(k) != Some(&Value::Bool(false));
    vec![
        Setting::toggle("hideWhenIdle", "Ukryj, gdy nic nie gra")
            .describe("Znika z docka, dopóki żaden odtwarzacz nie ma otwartych multimediów."),
        Setting::toggle("hideWhenPaused", "Ukryj także przy pauzie")
            .describe("Pojawia się tylko, gdy coś gra.")
            .when(move |c| on(c, "hideWhenIdle")),
        Setting::choice(
            "size",
            "Szerokość",
            &[("compact", "Wąska"), ("normal", "Normalna"), ("wide", "Szeroka")],
        ),
        Setting::toggle("showArt", "Pokazuj okładkę albumu").describe("Bez okładki pokazuje ikonę odtwarzacza."),
        Setting::choice(
            "secondLine",
            "Druga linia",
            &[("artist", "Wykonawca"), ("album", "Album"), ("app", "Odtwarzacz")],
        ),
        Setting::toggle("showControls", "Pokazuj przyciski").describe("Przyciski multimediów w samym bloku."),
        Setting::choice(
            "controlSet",
            "Przyciski",
            &[
                ("full", "Poprzedni, odtwarzaj i następny"),
                ("playPause", "Tylko odtwarzaj/wstrzymaj"),
            ],
        )
        .when(move |c| on(c, "showControls")),
        Setting::toggle("showProgress", "Pokazuj pasek postępu"),
        Setting::choice(
            "clickAction",
            "Kliknięcie utworu",
            &[
                ("open", "Otwórz odtwarzacz"),
                ("playPause", "Odtwarzaj/wstrzymaj"),
                ("none", "Nic"),
            ],
        )
        .describe("Co się dzieje po kliknięciu okładki albo tytułu."),
        Setting::toggle("hoverFlyout", "Panel po najechaniu").describe(
            "Duża okładka, czas, przyciski, głośność i przełączanie odtwarzaczy, jak panel multimediów Windows.",
        ),
        Setting::toggle("flyoutVolume", "Głośność w panelu")
            .describe("Głośność samego odtwarzacza, jak w mikserze głośności (nie głośność ogólna).")
            .when(move |c| on(c, "hoverFlyout")),
        Setting::toggle("tileVolume", "Głośność odtwarzacza w bloku")
            .describe("Suwak głośności samego odtwarzacza obok przycisków."),
    ]
}

/// The tile's slider: a speaker button and the slider of the player's own session.
const VOLUME_W: f32 = 96.0;

thread_local! {
    /// The player lookups the tiles that show the slider hold, by widget instance.
    static VOLUME_WATCHES: RefCell<HashMap<String, Unsub>> = RefCell::new(HashMap::new());
}

/// Holds the player's session lookup while the instance shows its slider, and lets it go when not.
fn sync_volume_watch(instance: &str, wanted: bool) {
    let held = VOLUME_WATCHES.with(|w| w.borrow().contains_key(instance));
    if held == wanted {
        return;
    }
    let instance = instance.to_string();
    // Not during the render: the first lookup writes the player's store.
    crate::rt::post(move || {
        if wanted {
            let held = VOLUME_WATCHES.with(|w| w.borrow().contains_key(&instance));
            if !held {
                let release = watch_player_slow();
                VOLUME_WATCHES.with(|w| w.borrow_mut().insert(instance, release));
            }
        } else if let Some(release) = VOLUME_WATCHES.with(|w| w.borrow_mut().remove(&instance)) {
            release();
        }
    });
}

/// The player's own volume in the tile; disabled (never the master volume) without a session
/// that is surely the player's.
fn tile_volume(preview: bool, tip_id: &str) -> El {
    let v = if preview {
        PlayerVolume::Found {
            id: String::new(),
            level: 60,
            muted: false,
        }
    } else {
        player_volume()
    };
    let (level, muted, enabled) = match &v {
        PlayerVolume::Found { level, muted, .. } => (*level, *muted, true),
        _ => (0, false, false),
    };
    let shown = if muted { 0 } else { level };
    let glyph = |color: &'static str| {
        text(char::from_u32(volume_glyph(shown, muted)).unwrap_or(' ').to_string()).s(move |s| {
            s.font_size(14.0)
                .font(crate::menu::FLUENT_FONT)
                .fg(color)
                .line_height(1.0)
        })
    };
    let button = if enabled && !preview {
        round_button(Some(24.0), None, toggle_player_mute, glyph(ui::TEXT))
    } else {
        view()
            .s(|s| s.w(24).h(24).align(Align::Center).justify(Justify::Center).opacity(0.4))
            .child(glyph(ui::TEXT))
    };
    let track = if enabled && !preview {
        slider(shown as f64, 0.0, 100.0, 1.0, set_player_volume)
    } else if enabled {
        slider(shown as f64, 0.0, 100.0, 1.0, |_| {})
    } else {
        disabled_track()
    };
    let mut out = row()
        .s(|s| s.align(Align::Center).gap(2).w(VOLUME_W).shrink(0))
        .child(button)
        .child(view().s(|s| s.flex(1).min_w(0)).child(track));
    if enabled && !preview {
        out = out.on_wheel(move |notches| {
            let steps = wheel_steps("player", notches);
            if steps != 0 {
                set_player_volume(level as f64 + steps as f64 * WHEEL_STEP);
            }
        });
    }
    if let Some(note) = player_volume_note(&v).filter(|_| !preview) {
        out = crate::menu::hover_tip::with_hover_tip(
            out,
            tip_id,
            std::rc::Rc::new(move || vec![note.to_string()]),
            false,
            true,
        );
    }
    out
}

fn view_now_playing(ctx: &Ctx, preview: bool) -> El {
    let m = media();
    // Read at render: the media clock (each whole second while playing) re-renders with a new position.
    let _ = MEDIA_CLOCK.with(|t| *t.get());
    let progress = if m.duration > 0.0 {
        media_position() / m.duration
    } else {
        0.0
    };
    let get = |k: &str| ctx.get_str(k);
    let flag = |k: &str| ctx.get(k) != Value::Bool(false);
    let active = m.active && !m.title.is_empty();
    let l = ui::tile::lines();
    let size = get("size");
    let buttons = if !flag("showControls") {
        0
    } else if get("controlSet") == "playPause" {
        1
    } else {
        3
    };
    let control = ui::tile::control() as f32;
    let show_art = flag("showArt");
    let show_volume = ctx.get_bool("tileVolume");
    if !preview {
        sync_volume_watch(ctx.instance_id(), show_volume);
    }
    let width = inset() * 2.0
        + if show_art { art_size() + 8.0 } else { 0.0 }
        + text_width(&size)
        + if buttons > 0 {
            8.0 + buttons as f32 * control + (buttons as f32 - 1.0) * 5.0
        } else {
            0.0
        }
        + if show_volume { 8.0 + VOLUME_W } else { 0.0 };
    let click: Option<fn()> = match get("clickAction").as_str() {
        "playPause" => Some(play_pause),
        "none" => None,
        _ => Some(|| open_player(None)),
    };
    let line = |t: String, size: f64, weight: u16, color: &'static str| {
        text(t).s(move |s| {
            s.font_size(size)
                .weight(weight)
                .fg(color)
                .line_height(l.line_height)
                .nowrap()
                .ellipsis()
                .clip()
        })
    };
    let mut lines = column()
        .s(|s| s.flex(1).gap(l.gap).min_w(0))
        .child(line(
            if active { m.title.clone() } else { "Nic nie gra".into() },
            l.primary - 1.0,
            650,
            ui::TEXT,
        ))
        .child(line(second_line(&get("secondLine")), l.secondary, 400, ui::MUTED));
    if flag("showProgress") {
        // Under the text it belongs to, aligned with it, instead of along the tile's rounded edge.
        let h = device_px(2.0, false) as f32;
        let pct = ((progress * 1000.0).round() / 10.0) as f32;
        lines = lines.child(
            view()
                .s(|s| {
                    s.h(h)
                        .radius(h / 2.0)
                        .bg("rgba(var(--ink),0.12)")
                        .margin(Sides::all(0.0).top(2.0))
                })
                // No transition: the clock moves it once a second, a fraction of a pixel on most
                // tracks, and a 900 ms glide kept the dock rendering at the screen's rate the
                // whole time music played (hidden or not).
                .child(view().s(|s| s.w(Length::Pct(pct)).h(h).radius(h / 2.0).bg(ui::BLUE))),
        );
    }
    let mut body = if let (Some(f), true, false) = (click, active, preview) {
        pressable().on_click(f).s(|s| {
            s.row()
                .align(Align::Center)
                .gap(8)
                .flex(1)
                .min_w(0)
                .cursor(crate::ui::Cursor::Pointer)
        })
    } else {
        row().s(|s| s.align(Align::Center).gap(8).flex(1).min_w(0))
    };
    if show_art {
        body = body.child(art());
    }
    body = body.child(lines);
    let mut tile = Tile::new()
        .width(width.round())
        .padding(Sides::x(inset()))
        .preview(preview)
        .child(body);
    if buttons > 0 {
        let mut controls = row().s(|s| s.gap(5).align(Align::Center));
        if buttons == 3 {
            controls = controls.child(round_button(
                None,
                None,
                previous_track,
                glyphs::previous(13.0, ui::TEXT),
            ));
        }
        controls = controls.child(round_button(
            None,
            Some(ui::BLUE),
            play_pause,
            if m.playing {
                glyphs::pause(14.0, "#fff")
            } else {
                glyphs::play(14.0, "#fff")
            },
        ));
        if buttons == 3 {
            controls = controls.child(round_button(None, None, next_track, glyphs::next(13.0, ui::TEXT)));
        }
        tile = tile.child(controls);
    }
    if show_volume {
        tile = tile.child(tile_volume(preview, &format!("tip:{}:volume", ctx.instance_id())));
    }
    // Resting the pointer on the tile opens the media flyout (big artwork, times, volume, players).
    media_hover(
        tile.build(),
        &format!("media:{}", ctx.instance_id()),
        preview || !flag("hoverFlyout"),
        flag("flyoutVolume"),
    )
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "now-playing",
            name: "Teraz odtwarzane",
            description: "Muzyka z dowolnego odtwarzacza (Spotify, przeglądarka, Apple Music) z przyciskami, głośnością i przełączaniem odtwarzacza po najechaniu.",
            category: Category::Media,
        },
        |ctx| {
            ctx.hold(use_media());
            ctx.hold(status_poller());
            ctx.on_dispose(hide_media_flyout);
            let instance = ctx.instance_id().to_string();
            ctx.on_dispose(move || {
                if let Some(release) = VOLUME_WATCHES.with(|w| w.borrow_mut().remove(&instance)) {
                    release();
                }
            });
        },
        |_, ctx, preview| view_now_playing(ctx, preview),
    )
    .config(default_config)
    .settings(settings())
    .hidden(|_: &(), ctx| {
        if ctx.get("hideWhenIdle") == Value::Bool(false) {
            return false;
        }
        let m = media();
        if !(m.active && !m.title.is_empty()) {
            return true;
        }
        ctx.get_bool("hideWhenPaused") && !m.playing
    })
    .menu(|_: &(), _| {
        let m = media();
        let mut sections = vec![vec![
            MenuItem::new(if m.playing { "Wstrzymaj" } else { "Odtwarzaj" }, play_pause).icon(if m.playing { "pause" } else { "play" }),
            MenuItem::new("Następny", next_track).icon("skip-forward"),
            MenuItem::new("Poprzedni", previous_track).icon("skip-back"),
        ]];
        // Every player with a session, the one the tile follows checked, as the Windows flyout pages them.
        if m.sources.len() > 1 {
            sections.push(
                m.sources
                    .iter()
                    .map(|s| {
                        let id = s.app_id.clone();
                        let label = if s.title.is_empty() {
                            source_name(&s.app_id)
                        } else {
                            format!("{} — {}", source_name(&s.app_id), s.title)
                        };
                        let item = MenuItem::new(&label, move || select_source(&id));
                        if s.app_id == m.app { item.icon("check") } else { item.image(player_icon(&s.app_id, 16.0)) }
                    })
                    .collect(),
            );
        }
        let mut extra = Vec::new();
        if !m.app.is_empty() {
            extra.push(MenuItem::new(&format!("Otwórz {}", source_name(&m.app)), || open_player(None)).icon("\u{E8A7}"));
        }
        let st = status();
        if st.has_audio {
            extra.push(
                MenuItem::new(if st.muted { "Wyłącz wyciszenie" } else { "Wycisz" }, toggle_mute)
                    .icon(if st.muted { "\u{E995}" } else { "\u{E74F}" }),
            );
        }
        extra.push(MenuItem::new("Ustawienia dźwięku", || launch("ms-settings:sound")).icon("settings"));
        sections.push(extra);
        sections
    })
}
