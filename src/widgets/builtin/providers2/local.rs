//! Port of `src/widgets/builtin/providers2/local.tsx`: the Gemini CLI quota and the OpenCode plan
//! (5 h, 7 days and the top model), both read from what those tools keep locally.

use super::badge;
use crate::menu::MenuItem;
use crate::services::ai_usage::{
    LocalUsage, UsageStatus, ai_usage, opencode_poller, refresh_opencode, reset_label, tokens_label,
};
use crate::services::hardware_perf::pl_number;
use crate::services::providers2_gemini::{GEMINI, gemini_demo, gemini_poller, gemini_usage, refresh_gemini};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::{Align, El, TextAlign, column, row, text};
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::builtin::ai::{
    AMBER, Ticker, demo, row_gap, short, shows_data, status_line, ticker_with, tight, tone, usd, when_label,
};
use crate::widgets::ui::{Tile, meter};
use crate::widgets::{Category, Definition, Meta, define};

// ---------------------------------------------------------------- Gemini CLI

const GEMINI_URL: &str = "https://aistudio.google.com/usage";

/// A name cut to `max` characters with an ellipsis (`m.slice(0, max - 1) + "…"`).
fn cut(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    } else {
        s.to_string()
    }
}

fn gemini() -> Definition {
    define(
        Meta {
            kind: "ai-gemini-cli",
            name: "Użycie Gemini CLI",
            description: "Pozostały dzienny limit na model w Gemini CLI (logowanie Google), ten sam co w /stats. Czyta logowanie Gemini CLI.",
            category: Category::Productivity,
        },
        |ctx| {
            if !ctx.is_preview() {
                ctx.hold(gemini_poller());
            }
            // Re-renders exactly when a shown "odnowienie za" label changes (the shared clock).
            ticker_with(ctx, || {
                GEMINI.with(|g| g.get().models.iter().filter_map(|m| m.resets_at).collect())
            })
        },
        |state: &Ticker, ctx, preview| {
            state.tick();
            let u = if preview { gemini_demo() } else { gemini_usage() };
            let ok = u.status == UsageStatus::Ok;
            let rows: Vec<_> = u.models.iter().take(2).cloned().collect();
            let tu = u.clone();
            let tip = move || {
                let mut lines = vec!["Gemini CLI: dzienny limit na model (ten sam co w /stats)".to_string()];
                lines.extend(tu.models.iter().map(|m| {
                    format!(
                        "{}: wykorzystano {}%{}",
                        m.model,
                        m.used,
                        m.resets_at.map_or(String::new(), |r| format!(
                            ", odnowienie za {} ({})",
                            reset_label(Some(r)),
                            when_label(r)
                        ))
                    )
                }));
                if tu.status != UsageStatus::Ok {
                    lines.push(if tu.note.is_empty() {
                        "Niedostępne".into()
                    } else {
                        tu.note.clone()
                    });
                }
                lines.push(if preview {
                    "Przykładowe dane".into()
                } else {
                    "Źródło: limit z logowania Google w Gemini CLI".into()
                });
                lines.push("Kliknij, aby otworzyć użycie w Google AI Studio".into());
                lines
            };
            let mut tile = Tile::new()
                .icon(brand_icon("googlegemini", None))
                .width(196)
                .on_click(|| launch(GEMINI_URL))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview);
            if let Some(first) = rows.first() {
                tile = if ok {
                    tile.value(format!("{}%", first.used), Some(tone(first.used)))
                } else {
                    tile
                };
            }
            let mut col = column().s(|s| s.flex(1).gap(row_gap(3.0)));
            if ok && !rows.is_empty() {
                for m in rows {
                    col = col.child(
                        row()
                            .s(|s| s.align(Align::Center).gap(6))
                            .child(text(cut(&m.model, 10)).s(|s| tight(s.font_size(10).weight(600).fg(ui::MUTED).w(52))))
                            .child(meter(m.used as f64 / 100.0, 40.0, Some(tone(m.used)), None))
                            .child(text(format!("{}%", m.used)).s(|s| {
                                tight(
                                    s.font_size(11)
                                        .weight(700)
                                        .fg(ui::TEXT)
                                        .tabular()
                                        .w(30)
                                        .text_align(TextAlign::End),
                                )
                            }))
                            .child(text(reset_label(m.resets_at)).s(|s| tight(s.font_size(10).fg(ui::MUTED).tabular()))),
                    );
                }
            } else {
                col = col.child(
                    row()
                        .s(|s| s.align(Align::Center).gap(6))
                        .child(badge("#4285f4", "G", None))
                        .child(text("Gemini CLI").s(|s| s.font_size(11).weight(600).fg(ui::TEXT))),
                );
                if !short() {
                    let (t, color) = if ok {
                        ("brak informacji o limicie".to_string(), ui::MUTED)
                    } else if u.status == UsageStatus::Loading {
                        ("wczytywanie…".into(), ui::MUTED)
                    } else {
                        (
                            if u.note.is_empty() { "niedostępne".into() } else { u.note.clone() },
                            if u.status == UsageStatus::Expired { AMBER } else { ui::MUTED },
                        )
                    };
                    col = col.child(text(t).s(move |s| s.font_size(10).fg(color)));
                }
            }
            tile.child(col).build()
        },
    )
    .hidden(|_: &Ticker, _| gemini_usage().status == UsageStatus::Missing)
    .menu(|_: &Ticker, _| {
        vec![vec![
            MenuItem::new("Odśwież teraz", || refresh_gemini(None)).icon("download"),
        ]]
    })
}

// ---------------------------------------------------------------- OpenCode plan (5 h + 7 days + top model)

fn usage_line(label: &str, tokens: f64, cost: f64) -> El {
    row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(text(label.to_string()).s(|s| tight(s.font_size(10).weight(600).fg(ui::MUTED).w(26))))
        .child(text(tokens_label(tokens)).s(|s| tight(s.font_size(11).weight(700).fg(ui::TEXT).tabular().flex(1))))
        .child(
            text(if cost > 0.0 { usd(cost) } else { String::new() })
                .s(|s| tight(s.font_size(10).fg(ui::MUTED).tabular())),
        )
}

fn opencode_tip(u: &LocalUsage, preview: bool) -> Vec<String> {
    let cost = |c: f64| {
        if c > 0.0 {
            format!(" · {}", usd(c))
        } else {
            String::new()
        }
    };
    let mut lines = vec![
        format!(
            "OpenCode, ostatnie 5 h: {} tokenów{}",
            pl_number(u.tokens_5h, 0),
            cost(u.cost_5h)
        ),
        format!(
            "Ostatnie 7 dni: {} tokenów{} · {} {}",
            pl_number(u.tokens_7d, 0),
            cost(u.cost_7d),
            u.messages_7d,
            crate::util::plural_pl(u.messages_7d as usize, "wiadomość", "wiadomości", "wiadomości")
        ),
    ];
    if let Some(t) = u.top.first() {
        lines.push(format!("Najczęściej używany model: {} ({}% tokenów)", t.model, t.share));
    }
    lines.push("Koszt to kwota, którą OpenCode zapisał dla każdej wiadomości".into());
    lines.push(if preview {
        "Przykładowe dane".into()
    } else if u.updated != 0.0 {
        format!("Źródło: lokalna baza OpenCode, odczyt {}", when_label(u.updated))
    } else {
        "Źródło: lokalna baza OpenCode".into()
    });
    lines
}

fn opencode_plan() -> Definition {
    define(
        Meta {
            kind: "ai-opencode-plan",
            name: "Plan OpenCode",
            description: "Tokeny i koszt OpenCode z ostatnich 5 h (sesja) i ostatnich 7 dni, z najczęściej używanym modelem. Odczyt z lokalnej bazy.",
            category: Category::Productivity,
        },
        |ctx| {
            if !ctx.is_preview() {
                ctx.hold(opencode_poller());
            }
        },
        |_: &(), ctx, preview| {
            let u = if preview { demo::opencode() } else { ai_usage().opencode };
            let top = u.top.first().cloned();
            let tu = u.clone();
            let tip = move || opencode_tip(&tu, preview);
            let data = shows_data(u.status);
            let mut tile = Tile::new()
                .icon(brand_icon("opencode", None))
                .width(if short() { 176 } else { 214 })
                .gap(10)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview);
            if data {
                tile = tile.value(tokens_label(u.tokens_5h), None);
            }
            if short() {
                tile = tile.lead_round();
            }
            // Badge and model are 30 px tall: on a 28 px tile the model is in the tip.
            let side = if short() {
                badge("#3b3b40", "O", None)
            } else {
                let mut c = column()
                    .s(|s| s.align(Align::Center).gap(3).w(58))
                    .child(badge("#3b3b40", "O", None))
                    .child(
                        text(top.as_ref().map_or("OpenCode".to_string(), |t| cut(&t.model, 11)))
                            .s(|s| s.font_size(9).fg(ui::MUTED).text_align(TextAlign::Center)),
                    );
                // Badge, model and share are 42 px tall: the share goes on a tile of 44 px and more.
                if let Some(t) = &top
                    && ui::tile::height() >= 44.0
                {
                    c = c.child(text(format!("{}%", t.share)).s(|s| s.font_size(9).fg(ui::FAINT).tabular()));
                }
                c
            };
            let body = if data {
                column()
                    .s(|s| s.flex(1).gap(row_gap(4.0)))
                    .child(usage_line("5h", u.tokens_5h, u.cost_5h))
                    .child(usage_line("tydz.", u.tokens_7d, u.cost_7d))
            } else {
                status_line(&u)
            };
            tile.child(side).child(body).build()
        },
    )
    .hidden(|_: &(), _| ai_usage().opencode.status == UsageStatus::Missing)
    .menu(|_: &(), _| vec![vec![MenuItem::new("Odśwież teraz", refresh_opencode).icon("download")]])
}

pub fn definitions() -> Vec<Definition> {
    vec![gemini(), opencode_plan()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_and_tips() {
        assert_eq!(cut("2.5 Flash Lite", 10), "2.5 Flash…");
        assert_eq!(cut("2.5 Pro", 10), "2.5 Pro");
        let lines = opencode_tip(&demo::opencode(), true);
        assert_eq!(lines[0], "OpenCode, ostatnie 5 h: 412\u{a0}000 tokenów · 0,84 USD");
        assert!(lines[1].ends_with("643 wiadomości"));
        assert_eq!(lines.last().unwrap(), "Przykładowe dane");
    }
}
