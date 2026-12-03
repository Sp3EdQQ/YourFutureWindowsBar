//! Port of `src/widgets/builtin/system.tsx`: CPU and RAM, live.

use crate::menu::MenuItem;
use crate::native::shell::launch;
use crate::services::system::{system, system_poller};
use crate::theme::ui;
use crate::ui::{Align, El, Justify, TextAlign, column, row, text};
use crate::widgets::ui::{Tile, meter};
use crate::widgets::{Category, Definition, Meta, define};

fn tone(v: u32) -> &'static str {
    if v >= 85 {
        ui::DANGER
    } else if v >= 65 {
        ui::ORANGE
    } else {
        ui::GREEN
    }
}

fn line(label: &str, value: u32) -> El {
    let l = ui::tile::lines();
    row()
        .s(|s| s.align(Align::Center).gap(7))
        .child(text(label).s(|s| {
            s.font_size(l.secondary - 1.0)
                .weight(600)
                .fg(ui::MUTED)
                .w(26)
                .line_height(l.line_height)
        }))
        .child(meter(value as f64 / 100.0, 62.0, Some(tone(value)), Some(4.0)))
        .child(text(format!("{value}%")).s(|s| {
            s.font_size(l.secondary)
                .weight(700)
                .fg(ui::TEXT)
                .tabular()
                .w(32)
                .text_align(TextAlign::End)
                .line_height(l.line_height)
        }))
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "system",
            name: "CPU i RAM",
            description: "Użycie procesora i pamięci na żywo.",
            category: Category::System,
        },
        |ctx| ctx.hold(system_poller().acquire()),
        |_, ctx, preview| {
            let s = system();
            let id = format!("tip:{}", ctx.instance_id());
            Tile::new()
                .width(146)
                .preview(preview)
                // As the CPU meter Task Manager leaves in the notification area: a click opens Task Manager.
                .on_click(|| launch("taskmgr.exe"))
                .tip(&id, || {
                    let s = system();
                    vec![
                        "Użycie teraz (średnia wszystkich rdzeni)".into(),
                        format!("Procesor: {}%", s.cpu),
                        format!("Pamięć: {}% w użyciu", s.ram),
                        "Kliknięcie: Menedżer zadań".into(),
                    ]
                })
                .child(
                    column()
                        .s(|st| st.gap(ui::tile::lines().gap + 2.0).flex(1).justify(Justify::Center))
                        .child(line("CPU", s.cpu))
                        .child(line("RAM", s.ram)),
                )
                .build()
        },
    )
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Menedżer zadań", || launch("taskmgr.exe")).icon("info"),
            MenuItem::new("Monitor zasobów", || launch("resmon.exe")).icon("search"),
            MenuItem::new("Informacje o systemie", || launch("ms-settings:about")).icon("settings"),
        ]]
    })
}
