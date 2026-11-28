//! GitHub Copilot, OpenRouter, Antigravity and Cursor tiles, modelled on opentaskbar's
//! `AiUsageWidget` (MIT) and drawn like the Codex tile: the brand, the plan, a meter per limit with
//! its reset, or a line saying what is missing.

use crate::menu::MenuItem;
use crate::services::ai_providers::{
    AI_PROVIDERS, Meter, OPENROUTER_SECRET, Provider, ProviderUsage, ai_providers, provider_poller, refresh,
};
use crate::services::ai_usage::{UsageStatus, UsageWindow, reset_label};
use crate::services::clock::now_ms;
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::{Align, El, column, row, text, view};
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

use super::{Brand, StatusOf, Ticker, limit_row, logo, row_gap, short, shows_data, status_line, ticker_with, tone};
use super::{tight, usd, when_label, window_line};

struct Info {
    provider: Provider,
    brand: Brand,
    kind: &'static str,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    url: &'static str,
    open_label: &'static str,
    /// Hidden in the dock while the service has no sign-in on this PC.
    hide_missing: bool,
}

const COPILOT: Info = Info {
    provider: Provider::Copilot,
    brand: Brand::Copilot,
    kind: "ai-copilot",
    name: "Użycie GitHub Copilot",
    title: "Copilot",
    description: "Żądania premium Copilota w tym miesiącu i kiedy się odnowią. Czyta logowanie GitHub CLI (gh auth login) albo edytora z Copilotem.",
    url: "https://github.com/settings/copilot",
    open_label: "Otwórz ustawienia Copilota",
    hide_missing: true,
};

const OPENROUTER: Info = Info {
    provider: Provider::OpenRouter,
    brand: Brand::OpenRouter,
    kind: "ai-openrouter",
    name: "Kredyty OpenRouter",
    title: "OpenRouter",
    description: "Ile kredytów OpenRouter zostało. Klucz API jest zaszyfrowany dla tego użytkownika Windows.",
    url: "https://openrouter.ai/settings/credits",
    open_label: "Otwórz kredyty OpenRouter",
    hide_missing: false,
};

const ANTIGRAVITY: Info = Info {
    provider: Provider::Antigravity,
    brand: Brand::Antigravity,
    kind: "ai-antigravity",
    name: "Limity Antigravity",
    title: "Antigravity",
    description: "Pule limitów Antigravity (Gemini, Claude) i kiedy się odnowią. Czyta logowanie Antigravity.",
    url: "https://antigravity.google",
    open_label: "Otwórz Antigravity",
    hide_missing: true,
};

const CURSOR: Info = Info {
    provider: Provider::Cursor,
    brand: Brand::Cursor,
    kind: "ai-cursor",
    name: "Użycie Cursor",
    title: "Cursor",
    description: "Wykorzystanie planu Cursor w tym okresie rozliczeniowym. Czyta sesję aplikacji Cursor (tylko odczyt).",
    url: "https://cursor.com/dashboard?tab=usage",
    open_label: "Otwórz panel Cursor",
    hide_missing: true,
};

fn in_hours(h: f64) -> Option<f64> {
    Some(now_ms() + h * 3_600_000.0)
}

fn meter(label: &str, long: &str, used: u32, resets_at: Option<f64>) -> Meter {
    Meter {
        label: label.into(),
        long_label: long.into(),
        window: UsageWindow { used, resets_at },
    }
}

/// Sample data for the gallery.
fn demo(p: Provider) -> ProviderUsage {
    let base = ProviderUsage {
        status: UsageStatus::Ok,
        updated: now_ms(),
        ..ProviderUsage::default()
    };
    match p {
        Provider::Copilot => ProviderUsage {
            plan: "Pro".into(),
            meters: vec![meter("mies.", "Żądania premium w tym miesiącu", 37, in_hours(96.0))],
            ..base
        },
        Provider::OpenRouter => ProviderUsage {
            meters: vec![meter("zuż.", "Kredyty", 38, None)],
            credits: Some((12.34, 20.0)),
            ..base
        },
        Provider::Antigravity => ProviderUsage {
            plan: "Pro".into(),
            meters: vec![
                meter("Gemini Pro", "Pula Gemini Pro", 64, in_hours(3.2)),
                meter("Claude", "Pula Claude", 22, in_hours(3.2)),
            ],
            ..base
        },
        Provider::Cursor => ProviderUsage {
            plan: "Pro".into(),
            meters: vec![meter(
                "mies.",
                "Plan w tym okresie rozliczeniowym",
                42,
                in_hours(14.0 * 24.0),
            )],
            ..base
        },
    }
}

fn usage(p: Provider, preview: bool) -> ProviderUsage {
    if preview { demo(p) } else { ai_providers().of(p).clone() }
}

fn resets(p: Provider) -> Vec<f64> {
    AI_PROVIDERS.with(|a| a.get().of(p).meters.iter().filter_map(|m| m.window.resets_at).collect())
}

fn status(u: &ProviderUsage) -> StatusOf<'_> {
    StatusOf {
        status: u.status,
        note: &u.note,
    }
}

/// "12,34 USD z 20 USD".
fn credits_line(left: f64, total: f64) -> String {
    format!("{} z {}", usd(left), usd(total))
}

/// The brand, its name with the plan in small type, and a value on the right.
fn header(brand: Brand, title: &str, plan: &str, right: &str) -> El {
    row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(logo(brand, None))
        .child(
            row()
                .s(|s| s.flex(1).align(Align::Baseline).gap(3).min_w(0))
                .child(text(title.to_string()).s(|s| s.font_size(11).weight(600).fg(ui::TEXT).nowrap()))
                .child((!plan.is_empty()).then(|| text(plan.to_string()).s(|s| s.font_size(9).fg(ui::FAINT)))),
        )
        .child((!right.is_empty()).then(|| text(right.to_string()).s(|s| s.font_size(10).fg(ui::MUTED).tabular())))
}

fn tip(info: &Info, u: &ProviderUsage, preview: bool) -> Vec<String> {
    let mut lines = vec![if u.plan.is_empty() {
        info.brand.mark().2.to_string()
    } else {
        format!("{} (plan {})", info.title, u.plan)
    }];
    if let Some((left, total)) = u.credits {
        lines.push(format!("Zostało {}", credits_line(left, total)));
    }
    if u.status == UsageStatus::Ok {
        lines.extend(u.meters.iter().map(|m| window_line(&m.long_label, Some(m.window))));
        if !u.note.is_empty() {
            lines.push(u.note.clone());
        }
    } else {
        lines.push(if u.note.is_empty() {
            "Niedostępne".into()
        } else {
            u.note.clone()
        });
    }
    lines.push(if preview {
        "Przykładowe dane".into()
    } else if u.updated != 0.0 && !u.source.is_empty() {
        format!("Źródło: {}, odczyt {}", u.source, when_label(u.updated))
    } else if u.updated != 0.0 {
        format!("Odczyt {}", when_label(u.updated))
    } else {
        "Wczytywanie…".into()
    });
    lines.push(format!("Kliknięcie: {}", info.open_label.to_lowercase()));
    lines
}

/// A meter row whose label may be a pool name ("Gemini Pro"): limit_row's 26 px label column
/// with room for it, cut with an ellipsis when longer.
fn meter_row(m: &Meter, meter_w: f32, reset: bool) -> El {
    if m.label.chars().count() <= 5 {
        return limit_row(&m.label, Some(m.window), Some(meter_w), reset);
    }
    let used = m.window.used;
    let mut r = row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(text(m.label.clone()).s(|s| {
            tight(
                s.font_size(10)
                    .weight(600)
                    .fg(ui::MUTED)
                    .w(64)
                    .nowrap()
                    .clip()
                    .ellipsis(),
            )
        }))
        .child(crate::widgets::ui::meter(
            used as f64 / 100.0,
            meter_w,
            Some(tone(used)),
            None,
        ))
        .child(text(format!("{used}%")).s(|s| {
            tight(
                s.font_size(11)
                    .weight(700)
                    .fg(ui::TEXT)
                    .tabular()
                    .w(30)
                    .text_align(crate::ui::TextAlign::End),
            )
        }));
    if reset {
        let label = reset_label(m.window.resets_at);
        if !label.is_empty() {
            r = r.child(text(label).s(|s| tight(s.font_size(10).fg(ui::MUTED).tabular())));
        }
    }
    r
}

fn body(info: &Info, u: &ProviderUsage) -> El {
    let data = shows_data(u.status) && (!u.meters.is_empty() || u.credits.is_some());
    let rows: Vec<&Meter> = u.meters.iter().take(2).collect();
    let right = match (u.credits, rows.first()) {
        (Some((left, _)), _) => usd(left),
        (None, Some(m)) if rows.len() == 1 => reset_label(m.window.resets_at),
        _ => String::new(),
    };
    if short() {
        // One row on a 28 px tile: the brand and the first meter; the rest is in the tip.
        return row()
            .s(|s| s.align(Align::Center).gap(6).flex(1).min_w(0))
            .child(logo(info.brand, None))
            .child(match rows.first() {
                Some(m) if data => view().s(|s| s.flex(1).min_w(0)).child(meter_row(m, 40.0, false)),
                _ => status_line(status(u)),
            });
    }
    if !data {
        return column()
            .s(|s| s.flex(1).gap(row_gap(3.0)).min_w(0))
            .child(header(info.brand, info.title, &u.plan, ""))
            .child(status_line(status(u)));
    }
    if rows.len() < 2 {
        let mut col = column()
            .s(|s| s.flex(1).gap(row_gap(3.0)).min_w(0))
            .child(header(info.brand, info.title, &u.plan, &right));
        if let Some(m) = rows.first() {
            col = col.child(meter_row(m, 52.0, false));
        }
        return col;
    }
    // Two limits: the brand beside them, each with its reset.
    row()
        .s(|s| s.align(Align::Center).gap(8).flex(1).min_w(0))
        .child(logo(info.brand, Some(16.0)))
        .child(
            column()
                .s(|s| s.flex(1).gap(row_gap(3.0)).min_w(0))
                .children(rows.iter().map(|m| meter_row(m, 36.0, true))),
        )
}

fn definition(info: &'static Info) -> Definition {
    let p = info.provider;
    let mut def = define(
        Meta {
            kind: info.kind,
            name: info.name,
            description: info.description,
            category: Category::Productivity,
        },
        move |ctx: &Ctx| {
            if !ctx.is_preview() {
                ctx.hold(provider_poller(p));
            }
            ticker_with(ctx, move || resets(p))
        },
        move |state: &Ticker, ctx, preview| {
            state.tick();
            // A saved or removed key redraws the tile at once.
            let _ = crate::services::secrets::version();
            let u = usage(p, preview);
            let tu = u.clone();
            let mut tile = Tile::new()
                .icon(logo(info.brand, Some(ui::app::icon() as f32)))
                .width(if u.meters.len() > 1 { 236 } else { 196 })
                .on_click(move || launch(info.url))
                .tip(&format!("tip:{}", ctx.instance_id()), move || tip(info, &tu, preview))
                .preview(preview);
            if shows_data(u.status) {
                if let Some((left, _)) = u.credits {
                    tile = tile.value(usd(left), None);
                } else if let Some(m) = u.meters.first() {
                    tile = tile.value(format!("{}%", m.window.used), Some(tone(m.window.used)));
                }
            }
            if short() {
                tile = tile.lead_round();
            }
            tile.child(body(info, &u)).build()
        },
    )
    .menu(move |_: &Ticker, _| {
        vec![vec![
            MenuItem::new("Odśwież teraz", move || refresh(p, None)).icon("download"),
            MenuItem::new(info.open_label, move || launch(info.url)).icon("star"),
        ]]
    });
    if info.hide_missing {
        def = def.hidden(move |_: &Ticker, _| ai_providers().of(p).status == UsageStatus::Missing);
    }
    def
}

pub fn definitions() -> Vec<Definition> {
    vec![
        definition(&COPILOT),
        definition(&OPENROUTER).settings(vec![
            Setting::secret(OPENROUTER_SECRET, "Klucz API", "sk-or-v1-…")
                .describe("Z openrouter.ai/settings/keys. Zamiast niego można ustawić zmienną OPENROUTER_API_KEY."),
        ]),
        definition(&ANTIGRAVITY),
        definition(&CURSOR),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tips() {
        let lines = tip(&OPENROUTER, &demo(Provider::OpenRouter), true);
        assert_eq!(lines[0], "OpenRouter");
        assert_eq!(lines[1], "Zostało 12,34 USD z 20,00 USD");
        assert_eq!(lines[2], "Kredyty: wykorzystano 38%");
        assert_eq!(lines[3], "Przykładowe dane");
        let missing = ProviderUsage {
            status: UsageStatus::Missing,
            note: "zaloguj się: gh auth login".into(),
            ..ProviderUsage::default()
        };
        let lines = tip(&COPILOT, &missing, false);
        assert_eq!(
            lines[..2],
            ["GitHub Copilot".to_string(), "zaloguj się: gh auth login".to_string()]
        );
    }
}
