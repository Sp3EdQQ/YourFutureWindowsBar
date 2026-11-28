//! Port of `src/widgets/builtin/revenue.tsx`: the first revenue tile — Stripe's net revenue of the
//! last 7/30/90 days with its running total and the change against the period before. Without a
//! key it shows sample data. (The finance tiles in `finance/` are its fuller successors.)

use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::net::http::{HttpError, get_json};
use crate::net::remote::{Done, Run, refresh_widget};
use crate::rt;
use crate::services::finance_providers::{num, price_in};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, Justify, text, view};
use crate::util::js_round;
use crate::widgets::ui::{Lines, Tile, sparkline};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const DAY: i64 = 86_400;
const DEMO: [f64; 24] = [
    62.0, 70.0, 66.0, 74.0, 71.0, 80.0, 77.0, 84.0, 82.0, 90.0, 86.0, 95.0, 99.0, 94.0, 104.0, 101.0, 110.0, 108.0,
    118.0, 115.0, 124.0, 131.0, 127.0, 138.0,
];
const DASHBOARD: &str = "https://dashboard.stripe.com";

#[derive(Clone, Debug, PartialEq)]
struct StripeTx {
    id: String,
    /// Cents.
    net: f64,
    /// Epoch seconds.
    created: i64,
    currency: String,
}

/// Every balance transaction since `since` (epoch seconds), up to 20 pages of 100. Blocking: on a worker.
fn stripe_transactions(key: &str, since: i64) -> Result<Vec<StripeTx>, HttpError> {
    let mut out = Vec::new();
    let mut after = String::new();
    let auth = format!("Bearer {key}");
    for _ in 0..20 {
        let mut url = format!("https://api.stripe.com/v1/balance_transactions?limit=100&created[gte]={since}");
        if !after.is_empty() {
            url.push_str(&format!("&starting_after={after}"));
        }
        let (body, _) = get_json(&url, &[("Authorization", &auth)], "Stripe")?;
        let data = parse_transactions(&body);
        let more = body["has_more"].as_bool().unwrap_or(false);
        let last = data.last().map(|t| t.id.clone());
        let empty = data.is_empty();
        out.extend(data);
        match last {
            Some(id) if more && !empty => after = id,
            _ => break,
        }
    }
    Ok(out)
}

fn parse_transactions(body: &Value) -> Vec<StripeTx> {
    body["data"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|t| StripeTx {
            id: t["id"].as_str().unwrap_or("").to_string(),
            net: num(&t["net"]),
            created: num(&t["created"]) as i64,
            currency: t["currency"].as_str().unwrap_or("usd").to_string(),
        })
        .collect()
}

/// The money of the tile: no cents ("2980 USD").
fn money(amount: f64, currency: &str) -> String {
    price_in(amount, currency, Some(0))
}

#[derive(Clone, Debug, PartialEq)]
struct RevenueState {
    total: f64,
    previous: f64,
    /// Whole percent against the period before.
    change: f64,
    /// The running total over the period, day by day.
    series: Vec<f64>,
    currency: String,
    demo: bool,
    error: String,
}

/// The period's sums from the transactions of two periods back: running total by day, the
/// period's total, the one before and the change in whole percent.
fn summarize(txs: &[StripeTx], now: i64, span: i64) -> (Vec<f64>, f64, f64, f64) {
    let mut days = vec![0.0; span as usize];
    let (mut current, mut previous) = (0.0, 0.0);
    for tx in txs {
        let age = (now - tx.created).div_euclid(DAY);
        if age < span {
            current += tx.net;
            if let Some(d) = days.get_mut((span - 1 - age.max(0)) as usize) {
                *d += tx.net;
            }
        } else {
            previous += tx.net;
        }
    }
    let mut running = 0.0;
    let series = days
        .iter()
        .map(|d| {
            running += d;
            running / 100.0
        })
        .collect();
    let change = if previous != 0.0 {
        js_round((current - previous) / previous.abs() * 100.0)
    } else {
        0.0
    };
    (series, current / 100.0, previous / 100.0, change)
}

struct Revenue {
    state: Store<RevenueState>,
    refresh: Rc<dyn Fn()>,
}

fn span_of(ctx: &Ctx) -> i64 {
    let n = ctx.get_f64("period", 30.0);
    if n.is_nan() || n < 1.0 { 30 } else { n as i64 }
}

fn setup(ctx: &Ctx) -> Revenue {
    let state = Store::new(RevenueState {
        total: 2980.0,
        previous: 2275.0,
        change: 31.0,
        series: DEMO.to_vec(),
        currency: "usd".into(),
        demo: true,
        error: String::new(),
    });
    let load: Rc<dyn Fn(Done)> = {
        let (state, ctx) = (state.clone(), ctx.clone());
        Rc::new(move |done: Done| {
            let key = ctx.get_str("stripeKey");
            if key.is_empty() {
                return done(Ok(()));
            }
            let now = (crate::services::clock::now_ms() / 1000.0).floor() as i64;
            let span = span_of(&ctx).max(1);
            let state = state.clone();
            rt::spawn(
                move || stripe_transactions(&key, now - 2 * span * DAY),
                move |r| {
                    match r {
                        Ok(txs) => {
                            let (series, total, previous, change) = summarize(&txs, now, span);
                            let currency = txs.first().map_or("usd".to_string(), |t| t.currency.clone());
                            state.update(|s| {
                                s.series = series;
                                s.total = total;
                                s.previous = previous;
                                s.change = change;
                                s.currency = currency;
                                s.demo = false;
                                s.error.clear();
                            });
                        }
                        Err(e) => state.update(|s| s.error = e.message),
                    }
                    done(Ok(()));
                },
            );
        })
    };
    let refresh: Rc<dyn Fn()> = {
        let load = load.clone();
        Rc::new(move || load(Box::new(|_| {})))
    };
    let failed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || !state.get().error.is_empty())
    };
    let run: Run = Rc::new(move |done| load(done));
    refresh_widget(ctx, Rc::new(|| 10 * 60_000), run, Some(failed));
    Revenue { state, refresh }
}

fn view_tile(w: &Revenue, ctx: &Ctx, preview: bool) -> El {
    let s = w.state.get().clone();
    let up = s.change >= 0.0;
    let span = span_of(ctx);
    let label = ctx.get_str("label");
    let mode = {
        let m = ctx.get_str("change");
        if m.is_empty() { "percent".to_string() } else { m }
    };
    let delta = if mode == "amount" {
        money((s.total - s.previous).abs(), &s.currency)
    } else {
        format!("{}%", s.change.abs())
    };
    let spark = (ui::tile::height() - 16.0).round().max(14.0) as f32;
    let color = if up { ui::GREEN } else { ui::DANGER };
    let tip = {
        let (state, ctx) = (w.state.clone(), ctx.clone());
        move || {
            let s = state.get().clone();
            let span = span_of(&ctx);
            let up = s.change >= 0.0;
            let sign = if up { "+" } else { "−" };
            vec![
                format!(
                    "{}: przychód netto z ostatnich {span} dni{}",
                    ctx.get_str("label"),
                    if s.demo { " (przykład)" } else { "" }
                ),
                format!(
                    "Teraz: {} · {span} dni wcześniej: {}",
                    money(s.total, &s.currency),
                    money(s.previous, &s.currency)
                ),
                format!(
                    "Zmiana: {sign}{}% ({sign}{})",
                    s.change.abs(),
                    money((s.total - s.previous).abs(), &s.currency)
                ),
                if s.error.is_empty() {
                    "Kliknięcie: pulpit Stripe".to_string()
                } else {
                    format!("Błąd: {}", s.error)
                },
            ]
        }
    };
    let mut tile = Tile::new()
        .lead_round()
        .preview(preview)
        .on_click(|| launch(DASHBOARD))
        .tip(&format!("tip:{}", ctx.instance_id()), tip)
        .child(
            view()
                .s(|st| {
                    st.w(16)
                        .h(16)
                        .radius(8)
                        .bg("#635bff")
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .shrink(0)
                })
                .child(text("S").s(|st| st.font_size(10).weight(800).fg("#fff").line_height(1.0))),
        )
        .child(
            Lines::new(
                if s.demo {
                    format!("{label} · demo")
                } else {
                    format!("{label} · {span} dni")
                },
                money(s.total, &s.currency),
            )
            .build(),
        )
        .child(sparkline(&s.series, 52.0, spark, color));
    if mode != "none" {
        tile = tile.child(
            Lines::new(
                format!("vs poprz. {span} dni"),
                format!("{} {delta}", if up { "▲" } else { "▼" }),
            )
            .align(Align::End)
            .value_first()
            .value_color(color)
            .build(),
        );
    }
    tile.build()
}

fn defaults() -> Map<String, Value> {
    json!({ "stripeKey": "", "label": "Przychód", "period": "30", "change": "percent" })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "revenue",
            name: "Przychód (Stripe)",
            description: "Przychód netto z ostatnich 30 dni z trendem. Bez klucza pokazuje dane przykładowe.",
            category: Category::Finance,
        },
        setup,
        view_tile,
    )
    .config(defaults)
    .settings(vec![
        Setting::text("label", "Tytuł", "Przychód", false),
        Setting::text("stripeKey", "Klucz ograniczony Stripe", "rk_live_…", true)
            .describe("Tylko odczyt salda (rk_live_…). Pusty pokazuje dane przykładowe."),
        Setting::choice(
            "period",
            "Okres",
            &[
                ("7", "Ostatnie 7 dni"),
                ("30", "Ostatnie 30 dni"),
                ("90", "Ostatnie 90 dni"),
            ],
        )
        .describe("Przychód sumuje ten okres; zmiana porównuje go z takim samym okresem tuż przed nim."),
        Setting::choice(
            "change",
            "Zmiana",
            &[
                ("percent", "W % (wzgl. poprzedniego okresu)"),
                ("amount", "Kwotowo (wzgl. poprzedniego okresu)"),
                ("none", "Nie pokazuj"),
            ],
        ),
    ])
    .menu(|w: &Revenue, _| {
        let refresh = w.refresh.clone();
        vec![vec![
            MenuItem::new("Odśwież teraz", move || refresh()).icon("download"),
            MenuItem::new("Otwórz pulpit Stripe", || launch(DASHBOARD)).icon("star"),
        ]]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_two_periods() {
        let now = 100 * DAY;
        let body = json!({ "data": [
            { "id": "a", "net": 1000, "created": now - 10, "currency": "eur" },
            { "id": "b", "net": 500, "created": now - DAY - 10, "currency": "eur" },
            { "id": "c", "net": 1000, "created": now - 8 * DAY, "currency": "eur" },
        ], "has_more": false });
        let txs = parse_transactions(&body);
        assert_eq!(txs.len(), 3);
        let (series, total, previous, change) = summarize(&txs, now, 7);
        assert_eq!(series.len(), 7);
        assert_eq!(series[5], 5.0);
        assert_eq!(series[6], 15.0);
        assert_eq!((total, previous, change), (15.0, 10.0, 50.0));
        assert_eq!(money(2980.0, "usd"), "2980\u{a0}USD");
    }
}
