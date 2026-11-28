//! Port of `src/widgets/builtin/providers2/keyed.tsx`: the tiles that answer with the user's own key:
//! the DeepSeek balance, the Z.ai GLM Coding Plan quota and DataFast visitors.

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::{Refresher, badge, bars, change_text, delta, error_text, moment_label, poll, refresh_item, tile_title};
use crate::menu::MenuItem;
use crate::services::ai_usage::reset_label;
use crate::services::providers2_keyed::{
    DeepseekBalance, ZaiQuota, ZaiWindow, datafast_visitors, deepseek_balance, zai_quota,
};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, TextAlign, column, row, text, view};
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::builtin::ai::{row_gap, tight, tone};
use crate::widgets::builtin::online::{compact, int, one_row};
use crate::widgets::ui::{Tile, meter};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[derive(Clone, PartialEq)]
pub struct Keyed<T> {
    pub data: T,
    pub demo: bool,
    pub error: String,
}

/// A keyed tile's state and its "Odśwież teraz".
pub struct KeyedState<T> {
    pub store: Store<Keyed<T>>,
    pub refresh: Refresher,
}

/// What a tile loads with its key: None without one (then the tile shows its sample data).
type Loader<T> = fn(&Ctx) -> Option<Box<dyn FnOnce(Box<dyn FnOnce(Result<T, String>)>)>>;

/// The state of a keyed tile: demo data until a key is set (and always in the gallery), then the
/// provider's answer, refreshed every `minutes` (or the config's `refresh`) through the remote
/// refresh loop. An answer that comes after a newer request started is dropped.
fn keyed<T: Clone + 'static>(ctx: &Ctx, demo: fn() -> T, load: Loader<T>, minutes: f64) -> KeyedState<T> {
    let store = Store::new(Keyed {
        data: demo(),
        demo: true,
        error: String::new(),
    });
    if ctx.is_preview() {
        return KeyedState {
            store,
            refresh: Refresher::default(),
        };
    }
    let seq = Rc::new(Cell::new(0u64));
    let (s, c) = (store.clone(), ctx.clone());
    let run = move |finish: Box<dyn FnOnce()>| {
        let id = seq.get() + 1;
        seq.set(id);
        match load(&c) {
            None => {
                s.set(Keyed {
                    data: demo(),
                    demo: true,
                    error: String::new(),
                });
                finish();
            }
            Some(task) => {
                let (s, seq) = (s.clone(), seq.clone());
                task(Box::new(move |r| {
                    if id == seq.get() {
                        s.update(|k| match r {
                            Ok(data) => {
                                k.data = data;
                                k.demo = false;
                                k.error.clear();
                            }
                            Err(e) => k.error = error_text(&e).to_string(),
                        });
                    }
                    finish();
                }));
            }
        }
    };
    let f = store.clone();
    let refresh = poll(ctx, run, minutes, move || !f.get().error.is_empty());
    KeyedState { store, refresh }
}

/// Badge, title with its tag, then an optional muted text and value on the right.
fn title(
    color: &str,
    letter: &str,
    t: &str,
    demo: bool,
    error: &str,
    right: &str,
    value: Option<(String, &str)>,
) -> El {
    let mut r = row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(badge(color, letter, None))
        .child(tile_title(t, demo, error));
    if !right.is_empty() {
        r = r.child(text(right.to_string()).s(|s| s.font_size(10).fg(ui::MUTED).tabular()));
    }
    if let Some((v, c)) = value {
        let c = c.to_string();
        r = r.child(text(v).s(move |s| s.font_size(12).weight(700).fg(c.as_str()).tabular()));
    }
    r
}

/// An amount in its currency, pl-PL ("18,42 USD").
fn money(value: f64, currency: &str) -> String {
    format!(
        "{} {}",
        crate::services::hardware_perf::pl_number(crate::util::js_round(value * 100.0) / 100.0, 2),
        currency
    )
}

fn source_line(demo: bool, error: &str, provider: &str, source: &str) -> String {
    if demo {
        "Przykładowe dane: podaj klucz w ustawieniach".into()
    } else if !error.is_empty() {
        format!("{provider}: {error}")
    } else {
        format!("Źródło: {source}")
    }
}

// ---------------------------------------------------------------- DeepSeek

const DEEPSEEK_URL: &str = "https://platform.deepseek.com/usage";

fn deepseek_demo() -> DeepseekBalance {
    DeepseekBalance {
        available: true,
        currency: "USD".into(),
        total: 18.42,
        granted: 0.0,
        topped_up: 18.42,
    }
}

fn deepseek() -> Definition {
    define(
        Meta {
            kind: "ai-deepseek-balance",
            name: "Saldo DeepSeek",
            description: "Saldo konta API DeepSeek (doładowane i bonus), z oficjalnego API salda. API nie podaje wydatków za okres.",
            category: Category::Productivity,
        },
        |ctx| {
            keyed(
                ctx,
                deepseek_demo,
                |c| {
                    let key = c.get_str("key");
                    (!key.is_empty()).then(|| Box::new(move |k| deepseek_balance(&key, k)) as _)
                },
                15.0,
            )
        },
        |state: &KeyedState<DeepseekBalance>, ctx, preview| {
            let s = state.store.get().clone();
            let b = s.data.clone();
            let shown = money(b.total, &b.currency);
            let tone = if b.available { ui::TEXT } else { ui::DANGER };
            let tip_store = state.store.clone();
            let tip = move || {
                let s = tip_store.get().clone();
                let b = &s.data;
                vec![
                    format!(
                        "Saldo API DeepSeek: {}{}",
                        money(b.total, &b.currency),
                        if b.available { "" } else { " (za mało na wywołania)" }
                    ),
                    format!(
                        "Doładowane {} · bonus {}",
                        money(b.topped_up, &b.currency),
                        money(b.granted, &b.currency)
                    ),
                    "API podaje tylko bieżące saldo, nie wydatki za okres".into(),
                    source_line(s.demo, &s.error, "DeepSeek", "API salda DeepSeek (/user/balance)"),
                    "Kliknij, aby otworzyć użycie w DeepSeek".into(),
                ]
            };
            let one = one_row();
            let note = if !b.available {
                "brak środków".to_string()
            } else if b.granted > 0.0 {
                format!("bonus {}", money(b.granted, &b.currency))
            } else {
                "saldo".into()
            };
            Tile::new()
                .icon(brand_icon("deepseek", None))
                .value(shown.clone(), Some(tone))
                .width(if one { 196 } else { 170 })
                .on_click(|| launch(DEEPSEEK_URL))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(
                    column()
                        .s(|st| st.flex(1).gap(2))
                        // One row on a 28 px tile: the balance beside the title; the bonus is in the tip.
                        .child(title(
                            "#4d6bfe",
                            "D",
                            "DeepSeek",
                            s.demo,
                            &s.error,
                            "",
                            one.then(|| (shown.clone(), tone)),
                        ))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6).hidden(one))
                                .child(text(shown).s(move |st| st.font_size(13).weight(700).fg(tone).tabular()))
                                .child(text(note).s(|st| st.font_size(9).fg(ui::FAINT).flex(1))),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "key": "", "refresh": "15" })))
    .settings(vec![
        Setting::text("key", "Klucz API", "sk-…", true).describe(
            "platform.deepseek.com › API keys. Wysyłany tylko do api.deepseek.com. Pusty pokazuje przykładowe dane.",
        ),
    ])
    .menu(|state: &KeyedState<DeepseekBalance>, _| {
        vec![vec![
            refresh_item(&state.refresh),
            MenuItem::new("Otwórz użycie w DeepSeek", || launch(DEEPSEEK_URL)).icon("star"),
        ]]
    })
}

// ---------------------------------------------------------------- Z.ai GLM Coding Plan

fn zai_demo() -> ZaiQuota {
    let now = crate::services::clock::now_ms();
    ZaiQuota {
        plan: "Pro".into(),
        tokens: Some(ZaiWindow {
            used: 34,
            resets_at: Some(now + 2.6 * 3_600_000.0),
        }),
        mcp: Some((
            ZaiWindow {
                used: 12,
                resets_at: None,
            },
            120.0,
            1000.0,
        )),
    }
}

fn zai_url(region: &str) -> &'static str {
    if region == "cn" {
        "https://bigmodel.cn/usercenter/glm-coding/usage"
    } else {
        "https://z.ai/manage-apikey/subscription"
    }
}

/// "5h ▬▬── 34% 2h 10min".
fn quota_row(label: &str, used: Option<u32>, right: &str) -> El {
    let u = used.unwrap_or(0);
    let mut r = row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(text(label.to_string()).s(|s| tight(s.font_size(10).weight(600).fg(ui::MUTED).w(26))))
        .child(meter(u as f64 / 100.0, 56.0, Some(tone(u)), None))
        .child(text(used.map_or("—".to_string(), |u| format!("{u}%"))).s(move |s| {
            tight(
                s.font_size(11)
                    .weight(700)
                    .fg(if used.is_none() { ui::FAINT } else { ui::TEXT })
                    .tabular()
                    .w(30)
                    .text_align(TextAlign::End),
            )
        }));
    if !right.is_empty() {
        r = r.child(text(right.to_string()).s(|s| tight(s.font_size(10).fg(ui::MUTED).tabular())));
    }
    r
}

fn zai() -> Definition {
    define(
        Meta {
            kind: "ai-zai-coding-plan",
            name: "GLM Coding Plan (Z.ai)",
            description: "Wykorzystanie 5-godzinnego okna tokenów i miesięcznych wywołań MCP w GLM Coding Plan, tym samym zapytaniem co oficjalna wtyczka glm-plan-usage.",
            category: Category::Productivity,
        },
        |ctx| {
            keyed(
                ctx,
                zai_demo,
                |c| {
                    let (key, region) = (c.get_str("key"), c.get_str("region"));
                    (!key.is_empty()).then(|| Box::new(move |k| zai_quota(&key, &region, k)) as _)
                },
                5.0,
            )
        },
        |state: &KeyedState<ZaiQuota>, ctx, preview| {
            let s = state.store.get().clone();
            let q = s.data.clone();
            let tip_store = state.store.clone();
            let tip = move || {
                let s = tip_store.get().clone();
                let q = &s.data;
                let mut lines = vec![
                    if q.plan.is_empty() {
                        "GLM Coding Plan".to_string()
                    } else {
                        format!("GLM Coding Plan {}", q.plan)
                    },
                    match q.tokens {
                        Some(t) => format!(
                            "Tokeny w oknie 5 h: wykorzystano {}%{}",
                            t.used,
                            t.resets_at
                                .map_or(String::new(), |r| format!(", odnowienie {}", moment_label(r)))
                        ),
                        None => "Tokeny: brak danych".into(),
                    },
                ];
                if let Some((w, current, total)) = q.mcp {
                    lines.push(format!(
                        "Wywołania MCP w miesiącu: {}%{}",
                        w.used,
                        if total != 0.0 {
                            format!(" ({} z {})", int(current), int(total))
                        } else {
                            String::new()
                        }
                    ));
                }
                lines.push(source_line(
                    s.demo,
                    &s.error,
                    "Z.ai",
                    "zapytanie o limit z oficjalnej wtyczki glm-plan-usage",
                ));
                lines.push("Kliknij, aby otworzyć subskrypcję".into());
                lines
            };
            // Three rows (title, 5h, MCP) need a 44 px tile; below it the title gives way to the
            // badge on the left and the reset time moves onto the 5h row.
            let compact_rows = q.mcp.is_some() && ui::tile::height() < 44.0;
            let reset = reset_label(q.tokens.and_then(|t| t.resets_at));
            let region = ctx.get_str("region");
            let mut tile = Tile::new()
                .icon(badge("#2d5bff", "Z", Some(ui::app::icon() as f32)))
                .width(if compact_rows { 228 } else { 196 })
                .on_click(move || launch(zai_url(&region)))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview);
            if let Some(t) = q.tokens {
                tile = tile.value(format!("{}%", t.used), None);
            }
            if compact_rows {
                tile = tile.lead_round().child(badge("#2d5bff", "Z", None));
            }
            let mut col = column().s(|st| st.flex(1).gap(if compact_rows { row_gap(2.0) } else { 2.0 }));
            if !compact_rows {
                let plan = if q.plan.is_empty() {
                    "GLM".to_string()
                } else {
                    format!("GLM {}", q.plan)
                };
                col = col.child(title("#2d5bff", "Z", &plan, s.demo, &s.error, &reset, None));
            }
            col = col.child(quota_row(
                "5h",
                q.tokens.map(|t| t.used),
                if compact_rows { &reset } else { "" },
            ));
            if let Some((w, current, total)) = q.mcp {
                let right = if total != 0.0 {
                    format!("{}/{}", int(current), int(total))
                } else {
                    String::new()
                };
                col = col.child(quota_row("MCP", Some(w.used), &right));
            }
            tile.child(col).build()
        },
    )
    .config(|| obj(json!({ "key": "", "region": "global", "refresh": "5" })))
    .settings(vec![
        Setting::text("key", "Klucz API planu", "", true).describe(
            "Ten sam klucz, którego używasz w Claude Code i narzędziach z Coding Plan. Wysyłany tylko do Z.ai (lub Zhipu). Pusty pokazuje przykładowe dane.",
        ),
        Setting::choice(
            "region",
            "Platforma",
            &[("global", "Z.ai (api.z.ai)"), ("cn", "Zhipu (open.bigmodel.cn)")],
        ),
    ])
    .menu(|state: &KeyedState<ZaiQuota>, ctx| {
        let region = ctx.get_str("region");
        vec![vec![
            refresh_item(&state.refresh),
            MenuItem::new("Otwórz subskrypcję", move || launch(zai_url(&region))).icon("star"),
        ]]
    })
}

// ---------------------------------------------------------------- DataFast

fn datafast_demo() -> Vec<f64> {
    vec![
        212.0, 240.0, 198.0, 260.0, 301.0, 280.0, 190.0, 230.0, 275.0, 262.0, 318.0, 344.0, 296.0, 251.0,
    ]
}

/// The last 7 days and the 7 before them.
fn weeks(days: &[f64]) -> (f64, f64) {
    let n = days.len();
    let week = days[n.saturating_sub(7)..].iter().sum();
    let before = days[n.saturating_sub(14)..n.saturating_sub(7)].iter().sum();
    (week, before)
}

fn label_of(ctx: &Ctx) -> String {
    let l = ctx.get_str("label");
    if l.is_empty() { "DataFast".into() } else { l }
}

fn datafast() -> Definition {
    define(
        Meta {
            kind: "online-datafast",
            name: "DataFast (odwiedzający)",
            description: "Odwiedzający dziennie w ostatnich 14 dniach, suma tygodnia i zmiana względem poprzedniego tygodnia, z API DataFast.",
            category: Category::Productivity,
        },
        |ctx| {
            keyed(
                ctx,
                datafast_demo,
                |c| {
                    let (key, site) = (c.get_str("key"), c.get_str("websiteId"));
                    (!key.is_empty()).then(|| Box::new(move |k| datafast_visitors(&key, &site, 14, k)) as _)
                },
                15.0,
            )
        },
        |state: &KeyedState<Vec<f64>>, ctx, preview| {
            let s = state.store.get().clone();
            let (week, before) = weeks(&s.data);
            let label = label_of(ctx);
            let tip_store = state.store.clone();
            let tip_label = label.clone();
            let tip = move || {
                let s = tip_store.get().clone();
                let (week, before) = weeks(&s.data);
                vec![
                    format!("{tip_label}, odwiedzający w ostatnich 7 dniach: {}", int(week)),
                    if before > 0.0 {
                        format!(
                            "{} względem poprzednich 7 dni ({})",
                            change_text((week - before) / before * 100.0, 1),
                            int(before)
                        )
                    } else {
                        "Brak danych z poprzedniego tygodnia do porównania".into()
                    },
                    "Słupki: odwiedzający dziennie w ostatnich 14 dniach".into(),
                    source_line(s.demo, &s.error, "DataFast", "API DataFast"),
                    "Kliknij, aby otworzyć DataFast".into(),
                ]
            };
            let change: El = if before > 0.0 {
                delta((week - before) / before * 100.0, 0)
            } else {
                view()
                    .s(|st| st.flex(1).align(Align::End))
                    .child(text("7 dni").s(|st| st.font_size(10).fg(ui::FAINT)))
            };
            Tile::new()
                .icon(badge("#e7663b", "D", Some(ui::app::icon() as f32)))
                .value(compact(week), None)
                .width(196)
                .on_click(|| launch("https://datafa.st/dashboard"))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(
                    column()
                        .s(|st| st.flex(1).gap(2))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6))
                                .child(badge("#e7663b", "D", None))
                                .child(tile_title(&label, s.demo, &s.error))
                                .child(text(compact(week)).s(|st| st.font_size(12).weight(700).fg(ui::TEXT).tabular())),
                        )
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6).h(18).hidden(one_row()))
                                .child(bars(&s.data, 112.0, 16.0, "#e7663b", false))
                                .child(change),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "label": "DataFast", "key": "", "websiteId": "", "refresh": "15" })))
    .settings(vec![
        Setting::text("label", "Tytuł", "DataFast", false),
        Setting::text("key", "Klucz API", "df_…", true).describe(
            "Klucz witryny (df_…) lub token konta (dft_…, z analytics:read). Wysyłany tylko do datafa.st. Pusty pokazuje przykładowe dane.",
        ),
        Setting::text("websiteId", "ID witryny", "", false)
            .describe("Tylko z tokenem konta (dft_…).")
            .when(|c| c.get("key").and_then(Value::as_str).is_some_and(|k| k.starts_with("dft_"))),
        Setting::choice(
            "refresh",
            "Odświeżaj co",
            &[("5", "5 min"), ("15", "15 min"), ("30", "30 min"), ("60", "1 godz.")],
        ),
    ])
    .menu(|state: &KeyedState<Vec<f64>>, _| {
        vec![vec![
            refresh_item(&state.refresh),
            MenuItem::new("Otwórz DataFast", || launch("https://datafa.st/dashboard")).icon("star"),
        ]]
    })
}

pub fn definitions() -> Vec<Definition> {
    vec![deepseek(), zai(), datafast()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_and_money() {
        let (week, before) = weeks(&datafast_demo());
        assert_eq!((week, before), (1976.0, 1681.0));
        assert_eq!(weeks(&[5.0, 6.0]), (11.0, 0.0));
        assert_eq!(money(18.42, "USD"), "18,42 USD");
        assert_eq!(money(12345.6, "CNY"), "12\u{a0}345,60 CNY");
    }
}
