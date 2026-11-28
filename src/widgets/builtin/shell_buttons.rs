//! The Windows taskbar's shell buttons, after opentaskbar's: Search (Win+S) and Task View
//! (Win+Tab) with the virtual desktops: the previous, the next and a new one, sent as the
//! Ctrl+Win+←/→/D shortcuts as opentaskbar's VirtualDesktops does (Windows has no documented
//! interface for switching). Which desktop is shown, and how many there are, Explorer keeps in the
//! registry (VirtualDesktopIDs, CurrentVirtualDesktop).

use serde_json::{Map, Value, json};

use super::actions::{fluent, glyph};
use crate::menu::MenuItem;
use crate::native::registry::read_user_binary;
use crate::native::win32::{tap_keys, vk};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::{Justify, Sides, Style, row};
use crate::widgets::ui::{Tile, round_button};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const VK_TAB: u8 = 0x09;
const VK_CONTROL: u8 = 0x11;
const VK_LEFT: u8 = 0x25;
const VK_RIGHT: u8 = 0x27;
const VK_D: u8 = 0x44;
const VK_S: u8 = 0x53;
const VK_F4: u8 = 0x73;

mod g {
    pub const SEARCH: u32 = 0xe721;
    pub const TASK_VIEW: u32 = 0xe7c4;
    pub const BACK: u32 = 0xe76b;
    pub const FORWARD: u32 = 0xe76c;
    pub const ADD: u32 = 0xe710;
    pub const CLOSE: u32 = 0xe711;
    pub const SETTINGS: u32 = 0xe713;
}

/// Windows Search, as Win+S opens it.
pub fn open_search() {
    tap_keys(&[vk::LWIN, VK_S]);
}

/// Task View, as Win+Tab opens it.
pub fn task_view() {
    tap_keys(&[vk::LWIN, VK_TAB]);
}

pub fn previous_desktop() {
    tap_keys(&[VK_CONTROL, vk::LWIN, VK_LEFT]);
}

pub fn next_desktop() {
    tap_keys(&[VK_CONTROL, vk::LWIN, VK_RIGHT]);
}

pub fn new_desktop() {
    tap_keys(&[VK_CONTROL, vk::LWIN, VK_D]);
}

pub fn close_desktop() {
    tap_keys(&[VK_CONTROL, vk::LWIN, VK_F4]);
}

const DESKTOPS_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";

/// The shown desktop (from 1) and how many there are: `ids` is VirtualDesktopIDs (one 16-byte
/// GUID each), `current` CurrentVirtualDesktop. One desktop when Explorer keeps no list.
pub fn desktop_position(ids: &[u8], current: Option<&[u8]>) -> (usize, usize) {
    let count = ids.len() / 16;
    if count == 0 {
        return (1, 1);
    }
    let index = current
        .filter(|c| c.len() == 16)
        .and_then(|c| ids.as_chunks::<16>().0.iter().position(|id| id[..] == *c));
    (index.map_or(1, |i| i + 1), count)
}

/// The shown virtual desktop and the number of desktops, read now.
pub fn desktops() -> (usize, usize) {
    let ids = read_user_binary(DESKTOPS_KEY, "VirtualDesktopIDs").unwrap_or_default();
    let current = read_user_binary(DESKTOPS_KEY, "CurrentVirtualDesktop");
    desktop_position(&ids, current.as_deref())
}

fn tip_id(ctx: &Ctx, part: &str) -> String {
    format!("tip:{}:{part}", ctx.instance_id())
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn search() -> Definition {
    define(
        Meta {
            kind: "shell-search",
            name: "Wyszukaj",
            description: "Otwiera wyszukiwanie systemu Windows, jak Win+S.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            let mut tile = Tile::new()
                .width(ui::tile::height() as f32)
                .padding(Sides::all(0.0))
                .style(Style::new().justify(Justify::Center))
                .preview(preview)
                .tip(&tip_id(ctx, "search"), || vec!["Wyszukaj".into()])
                .child(glyph(g::SEARCH, None, None));
            if !preview {
                tile = tile.on_click(open_search);
            }
            tile.build()
        },
    )
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Ustawienia wyszukiwania", || launch("ms-settings:search")).icon(&fluent(g::SETTINGS)),
        ]]
    })
}

fn task_view_tip() -> Vec<String> {
    let (current, count) = desktops();
    vec![
        "Widok zadań".into(),
        if count > 1 {
            format!("Pulpit {current} z {count}")
        } else {
            "Jeden pulpit".into()
        },
    ]
}

fn task_view_widget() -> Definition {
    define(
        Meta {
            kind: "shell-task-view",
            name: "Widok zadań",
            description: "Widok zadań i pulpity wirtualne: poprzedni, następny i nowy pulpit. Kółko myszy nad przyciskiem przełącza pulpity.",
            category: Category::System,
        },
        |_| (),
        |_, ctx, preview| {
            let buttons = ctx.get("desktopButtons") != Value::Bool(false);
            let tile = Tile::new()
                .preview(preview)
                .tip(&tip_id(ctx, "taskview"), task_view_tip);
            let tile = if buttons {
                // Task View and the three desktop buttons, each its own round button.
                let size = (ui::tile::control() as f32).min(28.0);
                let small = ui::tile::control() as f32 * 0.8;
                let button = move |code: u32, f: fn(), size: f32| {
                    round_button(
                        Some(size),
                        Some("rgba(var(--ink),0.06)"),
                        move || {
                            if !preview {
                                f()
                            }
                        },
                        glyph(code, Some((size * 0.5).round()), None),
                    )
                };
                tile.padding(Sides::x(6.0)).child(
                    row()
                        .s(|s| s.gap(4))
                        .child(button(g::TASK_VIEW, task_view, size))
                        .child(button(g::BACK, previous_desktop, small))
                        .child(button(g::FORWARD, next_desktop, small))
                        .child(button(g::ADD, new_desktop, small)),
                )
            } else {
                let tile = tile
                    .width(ui::tile::height() as f32)
                    .padding(Sides::all(0.0))
                    .style(Style::new().justify(Justify::Center))
                    .child(glyph(g::TASK_VIEW, None, None));
                if preview { tile } else { tile.on_click(task_view) }
            };
            let el = tile.build();
            if preview {
                return el;
            }
            // The wheel up goes to the previous desktop, down to the next.
            el.on_wheel(|delta| {
                if delta > 0.0 {
                    previous_desktop()
                } else if delta < 0.0 {
                    next_desktop()
                }
            })
        },
    )
    .config(|| obj(json!({ "desktopButtons": true })))
    .settings(vec![Setting::toggle(
        "desktopButtons",
        "Pokazuj przyciski poprzedniego, następnego i nowego pulpitu",
    )])
    .menu(|_: &(), _| {
        let (_, count) = desktops();
        let mut desktops = vec![
            MenuItem::new("Widok zadań", task_view).icon(&fluent(g::TASK_VIEW)),
            MenuItem::new("Nowy pulpit", new_desktop).icon(&fluent(g::ADD)),
        ];
        if count > 1 {
            desktops.push(MenuItem::new("Poprzedni pulpit", previous_desktop).icon(&fluent(g::BACK)));
            desktops.push(MenuItem::new("Następny pulpit", next_desktop).icon(&fluent(g::FORWARD)));
            desktops.push(
                MenuItem::new("Zamknij bieżący pulpit", close_desktop)
                    .icon(&fluent(g::CLOSE))
                    .danger(),
            );
        }
        vec![
            desktops,
            vec![
                MenuItem::new("Ustawienia wielozadaniowości", || launch("ms-settings:multitasking"))
                    .icon(&fluent(g::SETTINGS)),
            ],
        ]
    })
}

/// The shell buttons, for the widget gallery.
pub fn definitions() -> Vec<Definition> {
    vec![search(), task_view_widget()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shown_desktop_is_found_in_the_list() {
        let ids: Vec<u8> = (0..48u8).collect();
        assert_eq!(desktop_position(&ids, Some(&ids[16..32])), (2, 3));
        assert_eq!(desktop_position(&ids, Some(&ids[32..48])), (3, 3));
        // Unknown or missing current desktop: the first; no list: one desktop.
        assert_eq!(desktop_position(&ids, Some(&[9u8; 16])), (1, 3));
        assert_eq!(desktop_position(&ids, None), (1, 3));
        assert_eq!(desktop_position(&ids, Some(&ids[0..8])), (1, 3));
        assert_eq!(desktop_position(&[], None), (1, 1));
    }
}
