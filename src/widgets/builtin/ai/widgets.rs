//! Port of `src/widgets/builtin/ai/widgets.tsx`: Claude (5 h), the Claude plan (5 h + weekly + the
//! model), ChatGPT/Codex, OpenCode and "Limity AI" (two providers side by side).

use serde_json::{Map, Value, json};

use super::{
    ALL_WINDOWS, Brand, Ticker, Window, demo, limit_row, limit_tip, logo, reading_label, row_gap, short, shows_data,
    status_line, ticker, tight, tone, usd, when_label,
};
use crate::menu::{MenuItem, fluent_glyph};
use crate::services::ai_usage::{
    LimitUsage, UsageStatus, UsageWindow, ai_usage, claude_models_poller, claude_poller, codex_poller, opencode_poller,
    refresh_claude, refresh_claude_models, refresh_codex, refresh_opencode, reset_label, tokens_label,
};
use crate::services::hardware_perf::pl_number;
use crate::services::providers2_gemini::{gemini_limits, gemini_poller, gemini_usage};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::{Align, El, TextAlign, column, row, text, view};
use crate::util::plural_pl;
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const CLAUDE_SOURCE: &str = "API użycia Anthropic, z logowaniem Claude Code";
const CODEX_SOURCE: &str = "limity, które Codex CLI otrzymał w ostatniej sesji";

const CLAUDE_USAGE_URL: &str = "https://claude.ai/settings/usage";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/codex/settings/usage";

fn tip_id(ctx: &Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// The brand, its name (with the plan in small type) and an optional value on the right.
fn header(brand: Brand, title: Option<&str>, plan: &str, right: &str) -> El {
    let name = title.unwrap_or(brand.mark().2).to_string();
    let mut r = row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(logo(brand, None))
        .child(
            row()
                .s(|s| s.flex(1).align(Align::Baseline).gap(3).min_w(0))
                .child(text(name).s(|s| s.font_size(11).weight(600).fg(ui::TEXT)))
                .child((!plan.is_empty()).then(|| text(plan.to_string()).s(|s| s.font_size(9).fg(ui::FAINT)))),
        );
    if !right.is_empty() {
        r = r.child(text(right.to_string()).s(|s| s.font_size(10).fg(ui::MUTED).tabular()));
    }
    r
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Claude,
    Codex,
}

fn limits_of(which: Which, preview: bool) -> LimitUsage {
    match (which, preview) {
        (Which::Claude, true) => demo::claude(),
        (Which::Codex, true) => demo::codex(),
        (Which::Claude, false) => ai_usage().claude,
        (Which::Codex, false) => ai_usage().codex,
    }
}

/// The session's share used, for a minimal tile's value: "37%" in the colour of its meter.
fn with_used_value(tile: Tile, u: &LimitUsage, w: Option<UsageWindow>) -> Tile {
    match w {
        Some(w) if shows_data(u.status) => tile.value(format!("{}%", w.used), Some(tone(w.used))),
        _ => tile,
    }
}

fn round_if_short(tile: Tile) -> Tile {
    if short() { tile.lead_round() } else { tile }
}

/// When the desktop app took the reading shown ("z 11:10"), in place of a reset time it lacks.
fn reading_text(u: &LimitUsage) -> El {
    text(reading_label(u.updated)).s(|s| tight(s.font_size(10).fg(ui::FAINT).tabular()))
}

fn refresh_item(f: impl Fn() + 'static) -> MenuItem {
    MenuItem::new("Odśwież teraz", f).icon("download")
}

fn open_claude_item() -> MenuItem {
    MenuItem::new("Otwórz użycie na claude.ai", || launch(CLAUDE_USAGE_URL)).icon("star")
}

fn open_codex_item() -> MenuItem {
    MenuItem::new("Otwórz użycie w ChatGPT", || launch(CODEX_USAGE_URL)).icon("star")
}

// ---------------------------------------------------------------- Claude (5 h)

fn claude() -> Definition {
    define(
        Meta {
            kind: "ai-claude",
            name: "Użycie Claude",
            description: concat!(
                "Limit 5-godzinnej sesji Claude (Pro/Max) i kiedy się odnowi. ",
                "Czyta logowanie Claude Code, a bez niego ostatni odczyt aplikacji Claude."
            ),
            category: Category::Productivity,
        },
        |ctx| {
            ctx.hold(claude_poller());
            ticker(ctx)
        },
        |state: &Ticker, ctx, preview| {
            state.tick();
            let u = limits_of(Which::Claude, preview);
            let tu = u.clone();
            let tip = move || {
                limit_tip(
                    "Claude",
                    &tu,
                    CLAUDE_SOURCE,
                    preview,
                    Some("Kliknij, aby otworzyć użycie na claude.ai"),
                    &ALL_WINDOWS,
                )
            };
            let tile = Tile::new()
                .icon(brand_icon("claude", None))
                .width(164)
                .on_click(|| launch(CLAUDE_USAGE_URL))
                .tip(&tip_id(ctx), tip)
                .preview(preview);
            let tile = round_if_short(with_used_value(tile, &u, u.session));
            let data = shows_data(u.status);
            if short() {
                // One row on a 28 px tile: the brand, the 5 h meter and its share; the plan and the
                // reset are in the tip.
                tile.child(logo(Brand::Claude, None))
                    .child(if data {
                        view()
                            .s(|s| s.flex(1).min_w(0))
                            .child(limit_row("5h", u.session, Some(60.0), false))
                    } else {
                        status_line(&u)
                    })
                    .build()
            } else {
                let right = if !data {
                    String::new()
                } else if u.from_app {
                    reading_label(u.updated)
                } else {
                    reset_label(u.session.and_then(|w| w.resets_at))
                };
                tile.child(
                    column()
                        .s(|s| s.flex(1).gap(4))
                        .child(header(Brand::Claude, None, &u.plan, &right))
                        .child(if data {
                            limit_row("5h", u.session, Some(74.0), false)
                        } else {
                            status_line(&u)
                        }),
                )
                .build()
            }
        },
    )
    .hidden(|_: &Ticker, _| ai_usage().claude.status == UsageStatus::Missing)
    .menu(|_: &Ticker, _| vec![vec![refresh_item(|| refresh_claude(None)), open_claude_item()]])
}

// ---------------------------------------------------------------- Claude plan (5 h + weekly + model)

fn claude_plan() -> Definition {
    define(
        Meta {
            kind: "ai-claude-plan",
            name: "Plan Claude",
            description: "Sesja 5 h, limit tygodniowy i najczęściej używany model w ostatnich 7 dniach w Claude Code.",
            category: Category::Productivity,
        },
        |ctx| {
            ctx.hold(claude_poller());
            ctx.hold(claude_models_poller());
            ticker(ctx)
        },
        |state: &Ticker, ctx, preview| {
            state.tick();
            let u = limits_of(Which::Claude, preview);
            let models = if preview {
                demo::claude_models()
            } else {
                ai_usage().claude_models
            };
            let top = models.first().cloned();
            let (tu, ttop) = (u.clone(), top.clone());
            let tip = move || {
                let mut lines = limit_tip(
                    "Claude",
                    &tu,
                    CLAUDE_SOURCE,
                    preview,
                    Some("Kliknij, aby otworzyć użycie na claude.ai"),
                    &ALL_WINDOWS,
                );
                if let Some(t) = &ttop {
                    // Before the source and click lines (and the hint above them on the app's reading).
                    let at = lines.len() - 2 - usize::from(tu.from_app && tu.status == UsageStatus::Ok);
                    lines.insert(
                        at,
                        format!(
                            "Najczęściej używany model w ostatnich 7 dniach: {} ({}% tokenów Claude Code)",
                            t.model, t.share
                        ),
                    );
                }
                lines
            };
            let tile = Tile::new()
                .icon(brand_icon("claude", None))
                .width(if short() { 204 } else { 226 })
                .gap(10)
                .on_click(|| launch(CLAUDE_USAGE_URL))
                .tip(&tip_id(ctx), tip)
                .preview(preview);
            let tile = round_if_short(with_used_value(tile, &u, u.session));
            // The logo and the model under it are 30 px tall: on a 28 px tile the model is in the tip.
            let side = if short() {
                logo(Brand::Claude, None)
            } else {
                let caption = top.as_ref().map_or_else(
                    || {
                        if u.plan.is_empty() {
                            "Claude".to_string()
                        } else {
                            u.plan.clone()
                        }
                    },
                    |t| t.model.clone(),
                );
                column()
                    .s(|s| s.align(Align::Center).gap(3).w(46))
                    .child(logo(Brand::Claude, Some(16.0)))
                    .child(text(caption).s(|s| s.font_size(9).fg(ui::MUTED).text_align(TextAlign::Center)))
            };
            let body = if shows_data(u.status) {
                let session = limit_row("5h", u.session, Some(36.0), true);
                column()
                    .s(|s| s.flex(1).gap(row_gap(5.0)))
                    .child(if u.from_app {
                        session.child(reading_text(&u))
                    } else {
                        session
                    })
                    .child(limit_row("tydz.", u.weekly, Some(36.0), true))
            } else {
                status_line(&u)
            };
            tile.child(side).child(body).build()
        },
    )
    .hidden(|_: &Ticker, _| ai_usage().claude.status == UsageStatus::Missing)
    .menu(|_: &Ticker, _| {
        vec![vec![
            refresh_item(|| {
                refresh_claude_models();
                refresh_claude(None);
            }),
            open_claude_item(),
        ]]
    })
}

// ---------------------------------------------------------------- ChatGPT / Codex

fn codex() -> Definition {
    define(
        Meta {
            kind: "ai-codex",
            name: "Użycie ChatGPT (Codex)",
            description: "Limity 5 h i tygodniowy planu ChatGPT, tak jak Codex CLI otrzymał je w ostatniej sesji.",
            category: Category::Productivity,
        },
        |ctx| {
            ctx.hold(codex_poller());
            ticker(ctx)
        },
        |state: &Ticker, ctx, preview| {
            state.tick();
            let u = limits_of(Which::Codex, preview);
            let tu = u.clone();
            let tip = move || {
                limit_tip(
                    "ChatGPT (Codex)",
                    &tu,
                    CODEX_SOURCE,
                    preview,
                    Some("Kliknij, aby otworzyć użycie w ChatGPT"),
                    &ALL_WINDOWS,
                )
            };
            let tile = Tile::new()
                .icon(logo(Brand::Codex, Some(ui::app::icon() as f32)))
                .width(196)
                .on_click(|| launch(CODEX_USAGE_URL))
                .tip(&tip_id(ctx), tip)
                .preview(preview);
            let tile = with_used_value(tile, &u, u.session);
            let mut col = column().s(|s| s.flex(1).gap(row_gap(3.0)));
            if shows_data(u.status) {
                col = col.child(limit_row("5h", u.session, Some(44.0), true)).child(limit_row(
                    "tydz.",
                    u.weekly,
                    Some(44.0),
                    true,
                ));
            } else if short() {
                col = col.child(
                    row()
                        .s(|s| s.align(Align::Center).gap(6))
                        .child(logo(Brand::Codex, None))
                        .child(status_line(&u)),
                );
            } else {
                col = col
                    .child(header(Brand::Codex, None, &u.plan, ""))
                    .child(status_line(&u));
            }
            tile.child(col).build()
        },
    )
    .hidden(|_: &Ticker, _| ai_usage().codex.status == UsageStatus::Missing)
    .menu(|_: &Ticker, _| vec![vec![refresh_item(refresh_codex), open_codex_item()]])
}

// ---------------------------------------------------------------- OpenCode

fn opencode() -> Definition {
    define(
        Meta {
            kind: "ai-opencode",
            name: "Użycie OpenCode",
            description: "Tokeny i koszt OpenCode z ostatnich 5 h i 7 dni oraz najczęściej używany model. Odczyt z lokalnej bazy.",
            category: Category::Productivity,
        },
        |ctx| ctx.hold(opencode_poller()),
        |_: &(), ctx, preview| {
            let u = if preview { demo::opencode() } else { ai_usage().opencode };
            let week = ctx.get_str("period") == "7d";
            let tokens = if week { u.tokens_7d } else { u.tokens_5h };
            let cost = if week { u.cost_7d } else { u.cost_5h };
            let data = shows_data(u.status);
            let tu = u.clone();
            let tip = move || {
                let mut lines = vec![
                    format!(
                        "OpenCode, {}: {} tokenów{}",
                        if week { "ostatnie 7 dni" } else { "ostatnie 5 h" },
                        pl_number(tokens, 0),
                        if cost > 0.0 {
                            format!(" · {} (koszt zapisany przez OpenCode)", usd(cost))
                        } else {
                            String::new()
                        }
                    ),
                    format!(
                        "Ostatnie 5 h: {} · ostatnie 7 dni: {}, {} {}",
                        tokens_label(tu.tokens_5h),
                        tokens_label(tu.tokens_7d),
                        tu.messages_7d,
                        plural_pl(tu.messages_7d as usize, "wiadomość", "wiadomości", "wiadomości")
                    ),
                ];
                if let Some(t) = tu.top.first() {
                    lines.push(format!("Najczęściej używany model: {} ({}% tokenów)", t.model, t.share));
                }
                lines.push(if preview {
                    "Przykładowe dane".into()
                } else if tu.updated != 0.0 {
                    format!("Źródło: lokalna baza OpenCode, odczyt {}", when_label(tu.updated))
                } else {
                    "Źródło: lokalna baza OpenCode".into()
                });
                lines
            };
            let mut tile = Tile::new()
                .icon(brand_icon("opencode", None))
                .width(168)
                .tip(&tip_id(ctx), tip)
                .preview(preview);
            if data {
                tile = tile.value(tokens_label(tokens), None);
            }
            let tile = round_if_short(tile);
            if short() {
                // One row on a 28 px tile (finance's oneRow): the brand and the tokens; the cost and
                // the period are in the tip.
                tile.child(logo(Brand::Opencode, None))
                    .child(text("OpenCode").s(|s| {
                        s.font_size(11)
                            .weight(600)
                            .fg(ui::TEXT)
                            .flex(1)
                            .min_w(0)
                            .clip()
                            .ellipsis()
                    }))
                    .child(if data {
                        text(tokens_label(tokens)).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular())
                    } else {
                        status_line(&u)
                    })
                    .build()
            } else {
                let right = if !data {
                    ""
                } else if week {
                    "7 dni"
                } else {
                    "5 h"
                };
                let body = if data {
                    row()
                        .s(|s| s.align(Align::End).gap(6))
                        .child(text(tokens_label(tokens)).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular()))
                        .child(view().s(|s| s.flex(1)))
                        .child(
                            text(if cost > 0.0 { usd(cost) } else { "tokeny".into() })
                                .s(|s| s.font_size(10).fg(ui::MUTED).tabular()),
                        )
                } else {
                    status_line(&u)
                };
                tile.child(
                    column()
                        .s(|s| s.flex(1).gap(2))
                        .child(header(Brand::Opencode, None, "", right))
                        .child(body),
                )
                .build()
            }
        },
    )
    .config(|| obj(json!({ "period": "5h" })))
    .settings(vec![Setting::choice(
        "period",
        "Wyróżnij",
        &[("5h", "Ostatnie 5 h"), ("7d", "Ostatnie 7 dni")],
    )])
    .hidden(|_: &(), _| ai_usage().opencode.status == UsageStatus::Missing)
    .menu(|_: &(), _| vec![vec![refresh_item(refresh_opencode)]])
}

// ---------------------------------------------------------------- AI limits (two providers)

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Claude,
    Codex,
    Gemini,
}

const PROVIDER_OPTIONS: [(&str, &str); 3] = [
    ("claude", "Claude"),
    ("codex", "ChatGPT (Codex)"),
    ("gemini", "Gemini CLI (dzienny limit)"),
];

const WINDOW_OPTIONS: [(&str, &str); 2] = [("session", "Sesja 5 h"), ("weekly", "Tygodniowe")];

fn as_provider(value: &str, fallback: Provider) -> Provider {
    match value {
        "claude" => Provider::Claude,
        "codex" => Provider::Codex,
        "gemini" => Provider::Gemini,
        _ => fallback,
    }
}

fn provider_limits(p: Provider, preview: bool) -> LimitUsage {
    match p {
        Provider::Gemini => gemini_limits(preview),
        Provider::Claude => limits_of(Which::Claude, preview),
        Provider::Codex => limits_of(Which::Codex, preview),
    }
}

fn provider_brand(p: Provider) -> Brand {
    match p {
        Provider::Claude => Brand::Claude,
        Provider::Codex => Brand::Codex,
        Provider::Gemini => Brand::Gemini,
    }
}

/// The window a line shows: the weekly one when chosen (Gemini has only its daily quota).
fn window_of(u: &LimitUsage, p: Provider, window: &str) -> Option<UsageWindow> {
    if window == "weekly" && p != Provider::Gemini {
        u.weekly
    } else {
        u.session
    }
}

fn provider_line(p: Provider, window: &str, preview: bool) -> El {
    let u = provider_limits(p, preview);
    let label = if p == Provider::Gemini {
        "dzień"
    } else if window == "weekly" {
        "tydz."
    } else {
        "5h"
    };
    row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(logo(provider_brand(p), Some(12.0)))
        .child(if shows_data(u.status) {
            limit_row(label, window_of(&u, p, window), Some(40.0), true)
        } else {
            status_line(&u)
        })
}

fn provider_tip(p: Provider, window: &str, preview: bool) -> Vec<String> {
    let usage = provider_limits(p, preview);
    let (name, source) = match p {
        Provider::Gemini => ("Gemini CLI (dzienny limit)", "limit z logowania Google w Gemini CLI"),
        Provider::Claude => ("Claude", CLAUDE_SOURCE),
        Provider::Codex => ("Codex", CODEX_SOURCE),
    };
    let windows = if p == Provider::Gemini || window != "weekly" {
        [Window::Session]
    } else {
        [Window::Weekly]
    };
    let all = limit_tip(name, &usage, source, preview, None, &windows);
    if p == Provider::Gemini {
        all.into_iter()
            .map(|l| l.replace("Sesja 5 h", "Limit dzienny"))
            .collect()
    } else {
        all
    }
}

fn uses_gemini(ctx: &Ctx) -> bool {
    ctx.get_str("first") == "gemini" || ctx.get_str("second") == "gemini"
}

fn limits() -> Definition {
    define(
        Meta {
            kind: "ai-limits",
            name: "Limity AI",
            description: "Dwóch dostawców obok siebie (Claude i ChatGPT/Codex): ile już wykorzystano i kiedy się odnowi.",
            category: Category::Productivity,
        },
        |ctx| {
            ctx.hold(claude_poller());
            ctx.hold(codex_poller());
            if uses_gemini(ctx) {
                ctx.hold(gemini_poller());
            }
            ticker(ctx)
        },
        |state: &Ticker, ctx, preview| {
            state.tick();
            let first = as_provider(&ctx.get_str("first"), Provider::Claude);
            let second = as_provider(&ctx.get_str("second"), Provider::Codex);
            let (fw, sw) = (ctx.get_str("firstWindow"), ctx.get_str("secondWindow"));
            let (tfw, tsw) = (fw.clone(), sw.clone());
            let tip = move || {
                let mut lines = provider_tip(first, &tfw, preview);
                lines.push(String::new());
                lines.extend(provider_tip(second, &tsw, preview));
                lines
            };
            // Minimal tile: the first line's share.
            let fu = provider_limits(first, preview);
            let tile = Tile::new()
                .icon(fluent_glyph(0xec4a, (ui::app::icon() - 4.0) as f32, ui::TEXT))
                .width(206)
                .lead_round()
                .tip(&tip_id(ctx), tip)
                .preview(preview);
            with_used_value(tile, &fu, window_of(&fu, first, &fw))
                .child(
                    column()
                        .s(|s| s.flex(1).gap(row_gap(4.0)))
                        .child(provider_line(first, &fw, preview))
                        .child(provider_line(second, &sw, preview)),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "first": "claude", "firstWindow": "session", "second": "codex", "secondWindow": "session" })))
    .settings(vec![
        Setting::choice("first", "Pierwszy wiersz", &PROVIDER_OPTIONS),
        Setting::choice("firstWindow", "Okno pierwszego", &WINDOW_OPTIONS),
        Setting::choice("second", "Drugi wiersz", &PROVIDER_OPTIONS),
        Setting::choice("secondWindow", "Okno drugiego", &WINDOW_OPTIONS),
    ])
    .hidden(|_: &Ticker, ctx| {
        let u = ai_usage();
        u.claude.status == UsageStatus::Missing
            && u.codex.status == UsageStatus::Missing
            && !(uses_gemini(ctx) && gemini_usage().status != UsageStatus::Missing)
    })
    .menu(|_: &Ticker, _| {
        vec![vec![
            refresh_item(|| {
                refresh_codex();
                refresh_claude(None);
            }),
            open_claude_item(),
            open_codex_item(),
        ]]
    })
}

pub fn definitions() -> Vec<Definition> {
    let mut list = vec![claude(), claude_plan(), codex(), opencode(), limits()];
    list.extend(super::providers::definitions());
    list
}
