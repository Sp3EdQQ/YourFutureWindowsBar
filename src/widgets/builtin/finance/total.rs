//! Port of `src/widgets/builtin/finance/total.tsx`: the revenue of every provider with a key,
//! summed in one currency, with a monthly goal and the pace towards it.

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::shared::{
    BIG_BADGE, Daily, DailyCb, RevenueSource, RevenueTip, TITLE_ROW, badge, badge_rows, cfg_on, cfg_or, cfg_str,
    chart_click, chart_menu, chart_row, compare_of, demo_daily, one_row, poll, refresh_item, revenue_defaults,
    revenue_settings, revenue_source, revenue_tip, tile_anchor, tile_title, trend,
};
use crate::menu::MenuItem;
use crate::menu::chart_panel::ChartSource;
use crate::net::http::HttpError;
use crate::net::remote::Done;
use crate::services::clock::local::local_time;
use crate::services::clock::now_ms;
use crate::services::finance_providers::{
    MoneyFormat, Task, all_settled, as_period, days_in_month, dodo_revenue, error_text, fx_rate, gumroad_revenue,
    history_days, invalidate, lemon_revenue, money, month_to_date, paddle_revenue, period_sum, polar_revenue,
    shopify_revenue, stripe_revenue, today,
};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, row, text, view};
use crate::util::js_round;
use crate::widgets::ui::{Tile, meter};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const LABEL: &str = "Łączny przychód";

fn defaults() -> Map<String, Value> {
    revenue_defaults(
        "bars",
        json!({
            "label": LABEL,
            "currency": "USD",
            "goal": "",
            "stripe": "", "polar": "", "lemon": "", "paddle": "", "gumroad": "",
            "shopifyDomain": "", "shopify": "", "dodo": "",
            "useStripe": true, "usePolar": true, "useLemon": true, "usePaddle": true,
            "useGumroad": true, "useShopify": true, "useDodo": true,
        }),
    )
}

type Source = (&'static str, Task<crate::services::finance_providers::Revenue>);

/// The providers with credentials that are switched on, each loading `days` of history.
fn sources(c: &Map<String, Value>, days: usize) -> Vec<Source> {
    let mut out: Vec<Source> = Vec::new();
    let key = |k: &str| Some(cfg_str(c, k)).filter(|s| !s.is_empty());
    if let Some(k) = key("stripe").filter(|_| cfg_on(c, "useStripe")) {
        out.push(("Stripe", Box::new(move |cb| stripe_revenue(&k, days, cb))));
    }
    if let Some(k) = key("polar").filter(|_| cfg_on(c, "usePolar")) {
        out.push(("Polar", Box::new(move |cb| polar_revenue(&k, days, cb))));
    }
    if let Some(k) = key("lemon").filter(|_| cfg_on(c, "useLemon")) {
        out.push(("Lemon Squeezy", Box::new(move |cb| lemon_revenue(&k, days, cb))));
    }
    if let Some(k) = key("paddle").filter(|_| cfg_on(c, "usePaddle")) {
        let sandbox = k.starts_with("pdl_sdbx");
        out.push(("Paddle", Box::new(move |cb| paddle_revenue(&k, sandbox, days, cb))));
    }
    if let Some(k) = key("gumroad").filter(|_| cfg_on(c, "useGumroad")) {
        out.push(("Gumroad", Box::new(move |cb| gumroad_revenue(&k, days, cb))));
    }
    if let (Some(k), Some(domain)) = (key("shopify"), key("shopifyDomain"))
        && cfg_on(c, "useShopify")
    {
        out.push(("Shopify", Box::new(move |cb| shopify_revenue(&domain, &k, days, cb))));
    }
    if let Some(k) = key("dodo").filter(|_| cfg_on(c, "useDodo")) {
        out.push(("Dodo", Box::new(move |cb| dodo_revenue(&k, false, days, cb))));
    }
    out
}

fn source_names(c: &Map<String, Value>) -> Vec<&'static str> {
    sources(c, 31).into_iter().map(|(n, _)| n).collect()
}

/// The display (and goal) currency; old text configs may hold "original" or lowercase codes.
fn display_currency(c: &Map<String, Value>) -> String {
    let code = cfg_str(c, "currency").to_uppercase();
    if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
        code
    } else {
        "USD".into()
    }
}

/// Every provider's days summed in the display currency.
struct Total {
    daily: Vec<f64>,
    currency: String,
    demo: bool,
    /// The providers that could not be read.
    failed: Vec<String>,
    error: Option<HttpError>,
    count: usize,
}

fn total_daily(c: &Map<String, Value>, days: usize, done: impl FnOnce(Total) + 'static) {
    let list = sources(c, days);
    let target = display_currency(c);
    if list.is_empty() {
        return done(Total {
            daily: demo_daily(260.0, 3.0, days),
            currency: target,
            demo: true,
            failed: Vec::new(),
            error: None,
            count: 0,
        });
    }
    let names: Vec<&'static str> = list.iter().map(|(n, _)| *n).collect();
    let tasks: Vec<Task<Vec<f64>>> = list
        .into_iter()
        .map(|(_, fetch)| {
            let target = target.clone();
            Box::new(move |cb: crate::services::finance_providers::Cb<Vec<f64>>| {
                fetch(Box::new(move |r| match r {
                    Ok(r) => fx_rate(&r.currency, &target, move |rate| {
                        cb(rate.map(|rate| r.daily.iter().map(|v| v * rate).collect()))
                    }),
                    Err(e) => cb(Err(e)),
                }))
            }) as Task<Vec<f64>>
        })
        .collect();
    let count = names.len();
    all_settled(tasks, move |results| {
        let mut daily = vec![0.0; days];
        let mut failed = Vec::new();
        let mut error = None;
        for (name, r) in names.into_iter().zip(results) {
            match r {
                Ok(values) => {
                    for (d, v) in values.into_iter().enumerate().take(days) {
                        daily[d] += v;
                    }
                }
                Err(e) => {
                    failed.push(name.to_string());
                    error.get_or_insert(e);
                }
            }
        }
        done(Total {
            daily,
            currency: target,
            demo: false,
            failed,
            error,
            count,
        });
    });
}

pub fn total_source(ctx: &Ctx) -> ChartSource {
    let c = ctx.config_map();
    let names = source_names(&c);
    let daily_ctx = ctx.clone();
    revenue_source(RevenueSource {
        ctx: ctx.clone(),
        title: cfg_or(&c, "label", LABEL),
        brand: (ui::GREEN.to_string(), "$".to_string()),
        source: if names.is_empty() {
            "żaden dostawca nie ma klucza".into()
        } else {
            format!("suma z {}", names.join(", "))
        },
        url: None,
        load_daily: Rc::new(move |days, cb: DailyCb| {
            total_daily(&daily_ctx.config_map(), days, move |r| {
                if r.count > 0 && r.failed.len() == r.count {
                    return cb(Err(r.error.unwrap_or(HttpError {
                        status: 0,
                        message: "?".into(),
                    })));
                }
                cb(Ok(Daily {
                    daily: r.daily,
                    currency: r.currency,
                    demo: r.demo,
                }))
            })
        }),
    })
}

fn secret(key: &'static str, label: &str, placeholder: &str) -> Setting {
    Setting::text(key, label, placeholder, true)
}

/// "Uwzględnij X", shown once X has a key.
fn count(key: &'static str, label: &str, has: fn(&Map<String, Value>) -> bool) -> Setting {
    Setting::toggle(key, &format!("Uwzględnij {label}")).when(has)
}

#[derive(Clone, Debug, PartialEq)]
pub struct TotalState {
    pub daily: Vec<f64>,
    pub demo: bool,
    pub error: String,
    pub failed: Vec<String>,
}

pub struct TotalWidget {
    pub state: Store<TotalState>,
    pub refresh: Rc<dyn Fn()>,
}

fn setup(ctx: &Ctx) -> TotalWidget {
    let state = Store::new(TotalState {
        daily: demo_daily(260.0, 3.0, 186),
        demo: true,
        error: String::new(),
        failed: Vec::new(),
    });
    let seq = Rc::new(Cell::new(0u64));
    // Every provider failed (one failing among others still shows the rest): the refresh backs off.
    let all_failed = Rc::new(Cell::new(false));
    let load: Rc<dyn Fn(Done)> = {
        let (state, ctx, seq, all_failed) = (state.clone(), ctx.clone(), seq.clone(), all_failed.clone());
        Rc::new(move |done: Done| {
            seq.set(seq.get() + 1);
            let id = seq.get();
            let c = ctx.config_map();
            let days = history_days(as_period(&cfg_str(&c, "period")), compare_of(&c), today());
            let (state, seq, all_failed) = (state.clone(), seq.clone(), all_failed.clone());
            total_daily(&c, days, move |r| {
                if id != seq.get() {
                    return done(Ok(()));
                }
                all_failed.set(r.count > 0 && r.failed.len() == r.count);
                if all_failed.get() {
                    let text = r.error.as_ref().map_or("brak połączenia", error_text).to_string();
                    state.update(|s| {
                        s.error = text;
                        s.failed = r.failed;
                    });
                    return done(Ok(()));
                }
                state.update(|s| {
                    s.error = if r.failed.is_empty() {
                        String::new()
                    } else {
                        format!("błędy: {}", r.failed.len())
                    };
                    s.daily = r.daily;
                    s.demo = r.demo;
                    s.failed = r.failed;
                });
                done(Ok(()));
            });
        })
    };
    let refresh: Rc<dyn Fn()> = {
        let load = load.clone();
        Rc::new(move || {
            invalidate("");
            load(Box::new(|_| {}));
        })
    };
    let failed: Rc<dyn Fn() -> bool> = Rc::new(move || all_failed.get());
    poll(ctx, load, 15.0, Some(failed), None);
    #[cfg(debug_assertions)]
    if !ctx.is_preview() {
        let ctx = ctx.clone();
        crate::menu::chart_panel::capture_on_start(move || total_source(&ctx));
    }
    TotalWidget { state, refresh }
}

/// The goal in the display currency: digits and dots only; 8000 on demo data without one.
fn goal_of(c: &Map<String, Value>, demo: bool) -> f64 {
    let goal = cfg_str(c, "goal");
    if demo && goal.is_empty() {
        return 8000.0;
    }
    let digits: String = goal.chars().filter(|ch| ch.is_ascii_digit() || *ch == '.').collect();
    digits.parse::<f64>().ok().filter(|g| g.is_finite()).unwrap_or(0.0)
}

/// What the month so far should be on pace: the goal times the part of the month gone.
fn expected_of(goal: f64) -> (f64, f64) {
    let now = local_time(now_ms());
    let month_days = days_in_month(now.wYear as i64, now.wMonth as i64 - 1) as f64;
    let gone = (now.wDay as f64 - 1.0 + now.wHour as f64 / 24.0) / month_days;
    (goal * gone, month_days)
}

fn view_total(w: &TotalWidget, ctx: &Ctx, preview: bool) -> El {
    let c = ctx.config_map();
    let st = w.state.get().clone();
    let currency = display_currency(&c);
    let format = if cfg_str(&c, "format") == "full" {
        MoneyFormat::Full
    } else {
        MoneyFormat::Compact
    };
    let t = today();
    let goal = goal_of(&c, st.demo);
    let mtd = month_to_date(&st.daily, t);
    let (expected, _) = expected_of(goal);
    let ahead = mtd >= expected;
    let label = cfg_or(&c, "label", LABEL);
    let shown = if goal != 0.0 {
        mtd
    } else {
        period_sum(&st.daily, as_period(&cfg_str(&c, "period")), t)
    };
    let tip = {
        let (state, ctx, label) = (w.state.clone(), ctx.clone(), label.clone());
        move || {
            let s = state.get().clone();
            let c = ctx.config_map();
            let currency = display_currency(&c);
            let format = if cfg_str(&c, "format") == "full" {
                MoneyFormat::Full
            } else {
                MoneyFormat::Compact
            };
            let names = source_names(&c);
            let source = if names.is_empty() {
                "żaden dostawca nie ma klucza".to_string()
            } else {
                format!(
                    "suma z {}, przeliczona na {currency} po dzisiejszym kursie",
                    names.join(", ")
                )
            };
            let goal = goal_of(&c, s.demo);
            if goal == 0.0 {
                return revenue_tip(&RevenueTip {
                    label: &label,
                    daily: &s.daily,
                    currency: &currency,
                    config: &c,
                    source: &source,
                    gross: false,
                    demo: s.demo,
                    error: &s.error,
                    click: Some("Kliknij, aby otworzyć wykres"),
                });
            }
            let mtd = month_to_date(&s.daily, today());
            let (expected, _) = expected_of(goal);
            let mut lines = vec![
                format!("{label}: {} w bieżącym miesiącu (od 1.)", money(mtd, &currency, format)),
                format!(
                    "Cel miesiąca: {} · osiągnięto {}%",
                    money(goal, &currency, format),
                    js_round(mtd / goal * 100.0)
                ),
                format!(
                    "{}: do teraz oczekiwano {} (cel × część miesiąca, która minęła)",
                    if mtd >= expected { "W tempie" } else { "Poniżej tempa" },
                    money(expected, &currency, format)
                ),
            ];
            if !s.failed.is_empty() {
                lines.push(format!("Błąd odczytu: {}", s.failed.join(", ")));
            }
            lines.push(if s.demo {
                "Dane przykładowe: podaj klucze w ustawieniach".into()
            } else {
                format!("Źródło: {source}")
            });
            lines.push("Kliknij, aby otworzyć wykres".into());
            lines
        }
    };
    let one = one_row();
    let mut title = row().s(|s| s.align(Align::Center).gap(6).h(TITLE_ROW));
    if one {
        title = title.child(badge(ui::GREEN, "$", None));
    }
    title = title
        .child(tile_title(&label, st.demo, &st.error))
        .child(text(money(shown, &currency, format)).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular()));
    let mut rows = vec![title];
    if !one {
        if goal != 0.0 {
            let color = if ahead { ui::GREEN } else { ui::ORANGE };
            rows.push(
                row()
                    .s(|s| s.align(Align::Center).gap(6).h(chart_row()))
                    .child(meter(mtd / goal, 84.0, Some(color), None))
                    .child(
                        view().s(|s| s.flex(1).align(Align::End)).child(
                            text(format!(
                                "{}% {}",
                                js_round(mtd / goal * 100.0),
                                if ahead { "w tempie" } else { "poniżej" }
                            ))
                            .s(|s| s.font_size(10).weight(700).fg(color).tabular()),
                        ),
                    ),
            );
        } else {
            rows.push(trend(&st.daily, &c, &cfg_or(&c, "chart", "bars"), Some(112.0)));
        }
    }
    let _ = BIG_BADGE;
    let mut tile = Tile::new()
        // Money.
        .icon(crate::menu::fluent_glyph(
            0xe8c7,
            ui::app::icon() as f32 - 4.0,
            ui::GREEN,
        ))
        .value(money(shown, &currency, MoneyFormat::Compact), None)
        .width(if one { 196 } else { 210 })
        .tip(&tile_anchor(ctx), tip)
        .preview(preview)
        .child(badge_rows(ui::GREEN, "$", rows));
    if !one {
        tile = tile.lead_round();
    }
    if !preview {
        let ctx = ctx.clone();
        tile = tile.on_click(chart_click("panel", None, move || total_source(&ctx)));
    }
    tile.build()
}

pub fn definition() -> Definition {
    let mut settings = vec![Setting::text("label", "Tytuł", LABEL, false)];
    settings.extend(revenue_settings(false, false, false));
    settings.extend([
        Setting::text("goal", "Cel miesięczny", "10000", false)
            .describe("Kwota w walucie wyświetlania. Pusty ukrywa pasek tempa."),
        secret("stripe", "Stripe: klucz ograniczony", "rk_live_…"),
        secret("polar", "Polar: token organizacji", "polar_oat_…"),
        secret("lemon", "Lemon Squeezy: klucz API", ""),
        secret("paddle", "Paddle: klucz API", "pdl_live_apikey_…"),
        secret("gumroad", "Gumroad: access token", ""),
        Setting::text("shopifyDomain", "Shopify: domena", "mojsklep.myshopify.com", false),
        secret("shopify", "Shopify: token Admin API", "shpat_…"),
        secret("dodo", "Dodo Payments: klucz API", ""),
        count("useStripe", "Stripe", |c| !cfg_str(c, "stripe").is_empty()),
        count("usePolar", "Polar", |c| !cfg_str(c, "polar").is_empty()),
        count("useLemon", "Lemon Squeezy", |c| !cfg_str(c, "lemon").is_empty()),
        count("usePaddle", "Paddle", |c| !cfg_str(c, "paddle").is_empty()),
        count("useGumroad", "Gumroad", |c| !cfg_str(c, "gumroad").is_empty()),
        count("useShopify", "Shopify", |c| {
            !cfg_str(c, "shopify").is_empty() && !cfg_str(c, "shopifyDomain").is_empty()
        }),
        count("useDodo", "Dodo Payments", |c| !cfg_str(c, "dodo").is_empty()),
    ]);
    define(
        Meta {
            kind: "finance-total",
            name: LABEL,
            description: "Sumuje przychód z okresu od wszystkich wybranych dostawców, w wybranej walucie, z miesięcznym celem i tempem.",
            category: Category::Finance,
        },
        setup,
        view_total,
    )
    .config(defaults)
    .settings(settings)
    .menu(|w: &TotalWidget, ctx| {
        let failed: Vec<MenuItem> = w
            .state
            .get()
            .failed
            .iter()
            .map(|name| MenuItem::new(&format!("{name}: błąd odczytu"), || {}).danger())
            .collect();
        let mut first = vec![refresh_item(w.refresh.clone())];
        let ctx = ctx.clone();
        first.extend(chart_menu(move || total_source(&ctx), None));
        if failed.is_empty() {
            vec![first]
        } else {
            vec![first, failed]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_and_goal() {
        let mut c = defaults();
        assert!(sources(&c, 31).is_empty());
        c.insert("stripe".into(), json!("rk_test"));
        c.insert("shopify".into(), json!("shpat"));
        assert_eq!(source_names(&c), vec!["Stripe"]);
        c.insert("shopifyDomain".into(), json!("a.myshopify.com"));
        assert_eq!(source_names(&c), vec!["Stripe", "Shopify"]);
        c.insert("useStripe".into(), json!(false));
        assert_eq!(source_names(&c), vec!["Shopify"]);
        assert_eq!(display_currency(&c), "USD");
        c.insert("currency".into(), json!("brl"));
        assert_eq!(display_currency(&c), "BRL");
        c.insert("currency".into(), json!("original"));
        assert_eq!(display_currency(&c), "USD");
        assert_eq!(goal_of(&c, true), 8000.0);
        assert_eq!(goal_of(&c, false), 0.0);
        c.insert("goal".into(), json!("R$ 12000"));
        assert_eq!(goal_of(&c, false), 12_000.0);
    }

    #[test]
    fn demo_total_without_keys() {
        let out = Rc::new(Cell::new(0usize));
        let o = out.clone();
        total_daily(&defaults(), 31, move |r| {
            assert!(r.demo);
            assert_eq!(r.currency, "USD");
            o.set(r.daily.len());
        });
        assert_eq!(out.get(), 31);
    }
}
