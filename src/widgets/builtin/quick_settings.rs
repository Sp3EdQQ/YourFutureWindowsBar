//! The quick settings tile: Wi-Fi, Bluetooth and Night Light switched from the dock, as the
//! buttons of Windows 11's quick settings, and a button to the dock's quick settings flyout
//! (the shortcuts and the Wi-Fi network list). While Windows applies a change the button pulses;
//! a refusal shows in its tip and as a red ring.

use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::hover_tip::with_hover_tip;
use crate::menu::system_flyout::{Page, open_system_flyout, toggle_system_flyout};
use crate::menu::{FLUENT_FONT, MenuItem};
use crate::services::quick_settings::{Toggle, quick, toggle, watch_quick};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::{Align, Animation, Cursor, Easing, El, Justify, Sides, StateStyle, Transform, pressable, text, view};
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

fn glyph(code: u32, size: f32, color: &str) -> El {
    let color = color.to_string();
    text(char::from_u32(code).unwrap_or(' ').to_string())
        .s(move |s| s.font_size(size).font(FLUENT_FONT).fg(color.as_str()).line_height(1.0))
}

fn toggle_glyph(t: Toggle) -> u32 {
    match t {
        Toggle::Wifi => 0xe701,
        Toggle::Bluetooth => 0xe702,
        Toggle::NightLight => 0xe708,
    }
}

fn setting_key(t: Toggle) -> &'static str {
    match t {
        Toggle::Wifi => "showWifi",
        Toggle::Bluetooth => "showBluetooth",
        Toggle::NightLight => "showNightLight",
    }
}

/// One toggle as a round button: accent-filled when on, pulsing while switching, faded when it
/// cannot be switched here, ringed red after a refusal.
fn chip(t: Toggle, ctx: &Ctx, preview: bool) -> El {
    let q = quick();
    let size = ui::tile::control() as f32;
    let (on, busy, enabled, error) = if preview {
        (t != Toggle::NightLight, false, true, false)
    } else {
        let pending = q.pending(t);
        (
            pending.or(q.get(t)).unwrap_or(false),
            pending.is_some(),
            q.get(t).is_some(),
            q.error(t).is_some() && pending.is_none(),
        )
    };
    let mut b = pressable().s(move |s| {
        let s = s
            .w(size)
            .h(size)
            .radius(size / 2.0)
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .bg(if on { ui::BLUE } else { "rgba(var(--ink),0.1)" })
            .border_width(if error { 1.5 } else { 0.0 })
            .border_color(ui::DANGER)
            .opacity(if enabled { 1.0 } else { 0.4 });
        let s = if busy {
            s.animation(Some(
                Animation::new(StateStyle::new().opacity(0.45), 700.0)
                    .infinite()
                    .alternate()
                    .easing(Easing::EaseInOut),
            ))
        } else {
            s
        };
        if enabled && !busy && !preview {
            s.cursor(Cursor::Pointer)
                .hover(StateStyle::new().transform(Transform::scale(1.06)))
                .active(StateStyle::new().transform(Transform::scale(0.92)))
        } else {
            s
        }
    });
    if enabled && !busy && !preview {
        b = b.on_click(move || toggle(t));
    }
    b = b.child(glyph(toggle_glyph(t), 14.0, if on { "#ffffff" } else { ui::TEXT }));
    let tip: Rc<dyn Fn() -> Vec<String>> = Rc::new(move || {
        let q = quick();
        let mut lines = vec![format!("{}: {}", t.label(), q.status_line(t).to_lowercase())];
        if q.get(t).is_some() && q.pending(t).is_none() {
            lines.push(
                if q.get(t) == Some(true) {
                    "Kliknij, aby wyłączyć"
                } else {
                    "Kliknij, aby włączyć"
                }
                .into(),
            );
        }
        lines
    });
    with_hover_tip(
        b,
        &format!("tip:{}:{}", ctx.instance_id(), setting_key(t)),
        tip,
        preview,
        false,
    )
}

fn anchor(ctx: &Ctx) -> String {
    format!("quick:{}", ctx.instance_id())
}

fn config() -> Map<String, Value> {
    json!({ "showWifi": true, "showBluetooth": true, "showNightLight": true })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "quick-settings",
            name: "Szybkie ustawienia",
            description: "Wi-Fi, Bluetooth i nocne światło jednym kliknięciem, a obok panel ze skrótami Windows i listą sieci Wi-Fi.",
            category: Category::System,
        },
        |ctx| ctx.hold(watch_quick()),
        |_, ctx, preview| {
            let size = ui::tile::control() as f32;
            let mut tile = Tile::new().padding(Sides::x(6.0)).gap(6).preview(preview);
            for t in Toggle::ALL {
                if ctx.get(setting_key(t)) != Value::Bool(false) {
                    tile = tile.child(chip(t, ctx, preview));
                }
            }
            let target = anchor(ctx);
            let mut more = pressable().s(move |s| {
                s.w(size * 0.75)
                    .h(size)
                    .radius(size / 2.0)
                    .shrink(0)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .cursor(Cursor::Pointer)
                    .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
            });
            if !preview {
                let target = target.clone();
                more = more.on_click(move || toggle_system_flyout(Page::Quick, &target));
            }
            let more = with_hover_tip(
                more.child(glyph(0xe70e, 11.0, ui::MUTED)),
                &format!("tip:{}:more", ctx.instance_id()),
                Rc::new(|| vec!["Szybkie ustawienia".into()]),
                preview,
                false,
            );
            view()
                .id(target)
                .s(|s| s.row().align(Align::Center).shrink(0))
                .child(tile.child(more).build())
        },
    )
    .config(config)
    .settings(vec![
        Setting::toggle("showWifi", "Wi-Fi"),
        Setting::toggle("showBluetooth", "Bluetooth"),
        Setting::toggle("showNightLight", "Nocne światło"),
    ])
    .menu(|_: &(), ctx| {
        let target = anchor(ctx);
        let q = quick();
        let item = |t: Toggle| {
            let label = match q.get(t) {
                Some(true) => format!("Wyłącz: {}", t.label()),
                Some(false) => format!("Włącz: {}", t.label()),
                None => format!("{}: niedostępne", t.label()),
            };
            MenuItem::new(&label, move || toggle(t)).icon(&char::from_u32(toggle_glyph(t)).unwrap_or(' ').to_string())
        };
        vec![
            vec![
                MenuItem::new("Szybkie ustawienia", move || open_system_flyout(Page::Quick, &target)).icon("settings"),
            ],
            Toggle::ALL.into_iter().map(item).collect(),
            vec![
                MenuItem::new("Ustawienia sieci Wi-Fi", || launch("ms-settings:network-wifi")).icon("settings"),
                MenuItem::new("Ustawienia Bluetooth", || launch("ms-settings:bluetooth")).icon("settings"),
                MenuItem::new("Ustawienia nocnego światła", || launch("ms-settings:nightlight")).icon("settings"),
            ],
        ]
    })
}

pub fn definitions() -> Vec<Definition> {
    vec![definition()]
}
