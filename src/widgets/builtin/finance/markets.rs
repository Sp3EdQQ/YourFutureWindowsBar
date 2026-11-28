//! Port of `src/widgets/builtin/finance/markets.tsx`: the market tiles — a crypto pair (Binance), a
//! stock with its chart and a watchlist (Yahoo Finance), and a currency pair (the ECB through
//! Frankfurter). None needs a key.

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::shared::{
    QuoteState, QuoteTile, QuoteWidget, as_chart, cfg_or, cfg_str, change_text, chart_click, chart_menu, chart_setting,
    choice_of, click_setting, currency_options, day_label, demo_series, display_currency_options, moment_label, poll,
    quote_setup, refresh_item, refresh_setting, status, tile_anchor,
};
use crate::menu::MenuItem;
use crate::menu::chart_panel::{Applied, ApplyFn, ChartSource, Mode, PanelOption, option, toggle_chart_panel};
use crate::net::http::HttpError;
use crate::net::remote::Done;
use crate::services::clock::now_ms;
use crate::services::finance_providers::{
    CompareTo, DAY_MS, Quote, Task, all_settled, as_crypto_window, as_fx_change, as_stock_range, binance_symbol,
    convert_quote, crypto_history, crypto_quote, error_text, fx_history, fx_history_before, fx_series, invalidate,
    price, price_in, stock_history, stock_quote,
};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, Cursor, Dir, El, Sides, StateStyle, pressable, row, text};
use crate::util::js_to_fixed;
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// The symbols other tiles of these types show, for "Porównaj z" (up to 3, without `me`).
fn other_symbols(types: &[&str], me: &str, of: impl Fn(&Map<String, Value>) -> Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    crate::config::get(|c| {
        for w in &c.widgets {
            if !types.contains(&w.kind.as_str()) {
                continue;
            }
            for s in of(&w.config) {
                if !s.is_empty() && s != me && !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    });
    out.truncate(3);
    out
}

/// Where the tile's change follows the range ("window" or none), the range the tile shows; else none.
fn applied_range(change: &str, range: &str) -> Applied {
    Applied {
        range: if change == "window" || change == "none" {
            range.to_string()
        } else {
            String::new()
        },
        compare: None,
    }
}

/// The price's currency when it was converted to the chosen display currency, else None (plain number).
fn shown_currency(display: &str, currency: &str) -> Option<String> {
    (!display.is_empty() && display != "original" && currency.eq_ignore_ascii_case(display))
        .then(|| display.to_string())
}

/// "351,91" or "5,78 R$", for the tips.
fn amount_text(value: f64, currency: Option<&str>, digits: Option<usize>) -> String {
    match currency {
        Some(c) => price_in(value, c, digits),
        None => price(value, digits),
    }
}

/// The source line of a market tip: where the numbers come from, or why they are samples.
fn source_line(state: &QuoteState, source: &str) -> String {
    let first = source.split(',').next().unwrap_or(source);
    if state.demo {
        format!("Dane przykładowe ({first} jeszcze nie odpowiedział)")
    } else if !state.error.is_empty() {
        format!("{first}: {}", state.error)
    } else {
        format!("Źródło: {source}")
    }
}

fn shared_tip(tip: impl Fn() -> Vec<String> + 'static) -> Option<Rc<dyn Fn() -> Vec<String>>> {
    Some(Rc::new(tip))
}

// ---------------------------------------------------------------- crypto

const QUOTE_ASSETS: [&str; 9] = ["USDT", "USDC", "FDUSD", "BRL", "EUR", "TRY", "BTC", "ETH", "BNB"];

/// A whole pair as typed (BTCUSDT) split into its base and quote asset: the shortest base of two
/// characters or more that leaves a known quote asset.
fn split_pair(t: &str) -> Option<(String, String)> {
    if !t.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return None;
    }
    (2..t.len())
        .find(|&i| QUOTE_ASSETS.contains(&&t[i..]))
        .map(|i| (t[..i].to_string(), t[i..].to_string()))
}

fn base_of(symbol: &str) -> String {
    let s = binance_symbol(if symbol.is_empty() { "BTC" } else { symbol });
    if s.is_empty() { "BTC".into() } else { s }
}

fn quote_of(c: &Map<String, Value>) -> String {
    cfg_or(c, "quote", "USDT").to_uppercase()
}

fn pair_of(c: &Map<String, Value>) -> String {
    format!("{}{}", base_of(&cfg_str(c, "symbol")), quote_of(c))
}

fn crypto_window_text(window: &str) -> &'static str {
    match window {
        "7d" => "ostatnie 7 dni (świece 4 h)",
        "30d" => "ostatnie 30 dni (świece 12 h)",
        "90d" => "ostatnie 3 miesiące (świece 1-dniowe)",
        "180d" => "ostatnie 6 miesięcy (świece 1-dniowe)",
        "1y" => "ostatni rok (świece 3-dniowe)",
        "5y" => "ostatnie 5 lat (świece tygodniowe)",
        _ => "ostatnie 24 h (świece 1 h)",
    }
}

/// The chart panel's ranges for crypto (Binance trades every day: 7 days rather than 5 business days).
fn crypto_ranges() -> Vec<PanelOption> {
    vec![
        option("24h", "1D"),
        option("7d", "7D"),
        option("30d", "1M"),
        option("90d", "3M"),
        option("180d", "6M"),
        option("1y", "1R"),
        option("5y", "5L"),
    ]
}

fn crypto_span(window: &str) -> &'static str {
    match window {
        "7d" => "7 dni",
        "30d" => "30 dni",
        "90d" => "3 miesiące",
        "180d" => "6 miesięcy",
        "1y" => "1 rok",
        "5y" => "5 lat",
        _ => "24 h",
    }
}

/// A typed symbol as a Binance pair: ETH with the tile's quote asset, or a whole pair as typed.
fn pair_from(text: &str, quote: &str) -> String {
    let t = binance_symbol(text);
    if split_pair(&t).is_some() {
        t
    } else {
        format!("{t}{quote}")
    }
}

fn binance_url(c: &Map<String, Value>) -> String {
    format!(
        "https://www.binance.com/pl/trade/{}_{}",
        base_of(&cfg_str(c, "symbol")),
        quote_of(c)
    )
}

/// The chart panel of the crypto tile.
pub fn crypto_source(ctx: &Ctx) -> ChartSource {
    let c = ctx.config_map();
    let base = base_of(&cfg_str(&c, "symbol"));
    let quote = quote_of(&c);
    let pair = pair_of(&c);
    let mut others = other_symbols(&["finance-crypto"], &pair, |w| vec![pair_of(w)]);
    if others.is_empty() {
        others = [format!("BTC{quote}"), format!("ETH{quote}")]
            .into_iter()
            .filter(|p| *p != pair)
            .collect();
    }
    let mut compares = vec![option("none", "Brak")];
    compares.extend(others.iter().map(|p| {
        let label = p.strip_suffix(quote.as_str()).unwrap_or(p);
        option(&format!("sym:{p}"), label)
    }));
    let (q1, q2) = (quote.clone(), quote.clone());
    let p1 = pair.clone();
    let (apply_ctx, applied_ctx) = (ctx.clone(), ctx.clone());
    ChartSource {
        key: ctx.instance_id().to_string(),
        anchor: tile_anchor(ctx),
        title: format!("{base}/{quote}"),
        brand: ("#f0b90b".into(), base.chars().next().unwrap_or('?').to_string()),
        mode: Mode::Price,
        ranges: crypto_ranges(),
        range: as_crypto_window(&cfg_str(&c, "window")).to_string(),
        compares,
        compare: "none".into(),
        symbol_input: Some("Inna: SOL".into()),
        intraday: Some(Rc::new(|r: &str| matches!(r, "24h" | "7d" | "30d"))),
        load: Rc::new(move |r, cb| crypto_history(&p1, r, cb)),
        load_compare: Some(Rc::new(move |r, compare, cb| match compare.strip_prefix("sym:") {
            Some(sym) => crypto_history(&pair_from(sym, &q1), r, move |h| cb(h.map(Some))),
            None => cb(Ok(None)),
        })),
        format: Rc::new(move |v, _| format!("{} {q2}", price(v, None))),
        source: "Binance, zamknięcie każdej świecy".into(),
        url: Some(binance_url(&c)),
        apply: Some(Rc::new(move |r: &str, _: &str| {
            apply_ctx.set_quiet("window", Value::String(r.to_string()));
            if cfg_str(&apply_ctx.config_map(), "change") != "none" {
                apply_ctx.set_quiet("change", Value::String("window".into()));
            }
            apply_ctx.save();
        })),
        applied: Some(Rc::new(move || {
            let c = applied_ctx.config_map();
            applied_range(&cfg_str(&c, "change"), as_crypto_window(&cfg_str(&c, "window")))
        })),
        flows: None,
    }
}

fn crypto_defaults() -> Map<String, Value> {
    json!({ "symbol": "BTC", "quote": "USDT", "window": "24h", "change": "24h", "chart": "line", "click": "panel", "refresh": "5" })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn crypto_key(c: &Map<String, Value>) -> String {
    format!("binance:{}:", pair_of(c))
}

pub fn crypto() -> Definition {
    let windows: Vec<(String, String)> = crypto_ranges()
        .into_iter()
        .map(|r| (r.value.clone(), crypto_span(&r.value).to_string()))
        .collect();
    define(
        Meta {
            kind: "finance-crypto",
            name: "Kryptowaluta",
            description: "Cena kryptowaluty na Binance w wybranej walucie kwotowania, ze zmianą i wykresem. Bez klucza.",
            category: Category::Finance,
        },
        |ctx| {
            // Older instances saved the whole pair (BTCUSDT) in `symbol`: split it once.
            if let Some((base, quote)) = split_pair(&cfg_str(&ctx.config_map(), "symbol").to_uppercase()) {
                ctx.set_quiet("symbol", Value::String(base));
                ctx.set_quiet("quote", Value::String(quote));
                ctx.save();
            }
            let w = quote_setup(
                ctx,
                Quote {
                    price: 64_850.0,
                    change: 1.84,
                    series: demo_series(64_850.0, 24, 1.0),
                    currency: "USDT".into(),
                    reference: Some(63_678.0),
                    reference_at: Some(now_ms() - DAY_MS),
                    ..Default::default()
                },
                Rc::new(|c, cb| {
                    let change = cfg_or(c, "change", "24h");
                    crypto_quote(&pair_of(c), &cfg_str(c, "window"), &change, cb)
                }),
                crypto_key,
                5.0,
            );
            #[cfg(debug_assertions)]
            if !ctx.is_preview() {
                let ctx = ctx.clone();
                crate::menu::chart_panel::capture_on_start(move || crypto_source(&ctx));
            }
            w
        },
        |w: &QuoteWidget, ctx, preview| {
            let c = ctx.config_map();
            let st = w.state.get().clone();
            let base = base_of(&cfg_str(&c, "symbol"));
            let quote = quote_of(&c);
            let change = cfg_or(&c, "change", "24h");
            let window = as_crypto_window(&cfg_str(&c, "window"));
            let tip = {
                let (state, ctx) = (w.state.clone(), ctx.clone());
                let (base, quote) = (base.clone(), quote.clone());
                move || {
                    let s = state.get().clone();
                    let c = ctx.config_map();
                    let change = cfg_or(&c, "change", "24h");
                    let window = crypto_window_text(&cfg_str(&c, "window"));
                    let q = &s.quote;
                    let mut lines = vec![format!("{base}/{quote}: {} {quote}", price(q.price, None))];
                    if change != "none"
                        && let Some(r) = q.reference.filter(|r| *r != 0.0)
                    {
                        let since = if change == "24h" {
                            "w ostatnich 24 h".to_string()
                        } else {
                            format!("od początku wykresu ({})", window.split(" (").next().unwrap_or(window))
                        };
                        lines.push(format!(
                            "{} {since}, z {}{}",
                            change_text(q.change, 2),
                            price(r, None),
                            q.reference_at.map_or(String::new(), |at| format!(" ({})", moment_label(at)))
                        ));
                    }
                    if cfg_str(&c, "chart") != "none" {
                        lines.push(format!("Wykres: {window}"));
                    }
                    lines.push(source_line(&s, "Binance, cena ostatniej transakcji"));
                    lines.push(if cfg_str(&c, "click") == "site" {
                        "Kliknij, aby otworzyć w Binance".into()
                    } else {
                        "Kliknij, aby otworzyć wykres".into()
                    });
                    lines
                }
            };
            let caption = if change == "24h" {
                "w ciągu 24 h".to_string()
            } else {
                format!(
                    "w zakresie {}",
                    crypto_ranges().iter().find(|r| r.value == window).map_or("1D", |r| r.label.as_str())
                )
            };
            let on_click = (!preview).then(|| {
                let ctx = ctx.clone();
                Rc::new(chart_click(&cfg_str(&c, "click"), Some(binance_url(&c)), move || crypto_source(&ctx)))
                    as Rc<dyn Fn()>
            });
            QuoteTile {
                title: base.clone(),
                state: st,
                color: "#f0b90b".into(),
                letter: base.chars().next().unwrap_or('?').to_string(),
                prefix: None,
                currency: None,
                digits: None,
                chart: as_chart(&cfg_str(&c, "chart"), "line"),
                delta: change != "none",
                caption: Some(caption),
                tip: shared_tip(tip),
                tip_id: Some(tile_anchor(ctx)),
                preview,
                on_click,
            }
            .build()
        },
    )
    .config(crypto_defaults)
    .settings(vec![
        Setting::text("symbol", "Kryptowaluta", "BTC", false).describe("Kod waluty: BTC, ETH, SOL…"),
        choice_of(
            "quote",
            "Waluta kwotowania",
            QUOTE_ASSETS.iter().map(|q| (q.to_string(), q.to_string())).collect(),
        )
        .describe("Tworzy parę Binance (BTC + USDT = BTCUSDT)."),
        Setting::choice(
            "change",
            "Zmiana",
            &[
                ("24h", "Ostatnie 24 h"),
                ("window", "Od początku wykresu"),
                ("none", "Brak"),
            ],
        ),
        chart_setting(),
        choice_of("window", "Zakres wykresu", windows)
            .when(|c| cfg_str(c, "chart") != "none" || cfg_str(c, "change") == "window"),
        click_setting(),
        refresh_setting(),
    ])
    .menu(|w: &QuoteWidget, ctx| {
        let mut first = vec![refresh_item(w.refresh.clone())];
        let c2 = ctx.clone();
        first.extend(chart_menu(move || crypto_source(&c2), Some(binance_url(&ctx.config_map()))));
        vec![first]
    })
}

// ---------------------------------------------------------------- stocks

fn range_label(range: &str) -> Option<&'static str> {
    Some(match range {
        "1d" => "dzisiejsza sesja",
        "5d" => "5 dni",
        "1mo" => "1 miesiąc",
        "3mo" => "3 miesiące",
        "6mo" => "6 miesięcy",
        "1y" => "1 rok",
        "5y" => "5 lat",
        _ => return None,
    })
}

/// The chart panel's ranges for stocks (Yahoo's own ranges).
fn stock_ranges() -> Vec<PanelOption> {
    vec![
        option("1d", "1D"),
        option("5d", "5D"),
        option("1mo", "1M"),
        option("3mo", "3M"),
        option("6mo", "6M"),
        option("1y", "1R"),
        option("5y", "5L"),
    ]
}

/// A ticker as the tiles name it: B3's ".SA" suffix dropped.
fn short_ticker(t: &str) -> &str {
    t.strip_suffix(".SA").unwrap_or(t)
}

fn ticker_letter(t: &str) -> String {
    t.trim_start_matches('^').chars().next().unwrap_or('?').to_string()
}

fn yahoo_url(ticker: &str) -> String {
    let mut out = String::from("https://finance.yahoo.com/quote/");
    for b in ticker.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Up to 4 tickers from what was typed ("AAPL, MSFT nvda").
fn tickers_of(text: &str) -> Vec<String> {
    text.split([',', ';', ' ', '\t', '\n', '\r'])
        .map(|t| t.trim().to_uppercase())
        .filter(|t| !t.is_empty())
        .take(4)
        .collect()
}

/// The chart panel of one ticker; `apply` saves the range into the tile.
struct StockSource {
    key: String,
    anchor: String,
    ticker: String,
    range: String,
    apply: ApplyFn,
    applied: Rc<dyn Fn() -> Applied>,
}

fn stock_source(o: StockSource) -> ChartSource {
    let t = o.ticker.to_uppercase();
    let others = other_symbols(&["finance-stock", "finance-watchlist"], &t, |w| {
        match w.get("tickers") {
            Some(Value::String(s)) => tickers_of(s),
            _ => vec![cfg_or(w, "ticker", "AAPL").trim().to_uppercase()],
        }
    });
    let mut compares = vec![option("none", "Brak")];
    compares.extend(others.iter().map(|s| option(&format!("sym:{s}"), short_ticker(s))));
    let t1 = t.clone();
    ChartSource {
        key: o.key,
        anchor: o.anchor,
        title: t.clone(),
        brand: ("#7b5cff".into(), ticker_letter(&t)),
        mode: Mode::Price,
        ranges: stock_ranges(),
        range: as_stock_range(&o.range).to_string(),
        compares,
        compare: "none".into(),
        symbol_input: Some("Inny: MSFT".into()),
        intraday: Some(Rc::new(|r: &str| matches!(r, "1d" | "5d" | "1mo"))),
        load: Rc::new(move |r, cb| stock_history(&t1, r, cb)),
        load_compare: Some(Rc::new(|r, compare, cb| match compare.strip_prefix("sym:") {
            Some(sym) => stock_history(sym, r, move |h| cb(h.map(Some))),
            None => cb(Ok(None)),
        })),
        format: Rc::new(|v, currency| amount_text(v, Some(currency), None)),
        source: "Yahoo Finance, opóźnienie do 15 min".into(),
        url: Some(yahoo_url(&t)),
        apply: Some(o.apply),
        applied: Some(o.applied),
        flows: None,
    }
}

fn range_setting(label: &str) -> Setting {
    Setting::choice(
        "range",
        label,
        &[
            ("1d", "1 dzień"),
            ("5d", "5 dni"),
            ("1mo", "1 miesiąc"),
            ("3mo", "3 miesiące"),
            ("6mo", "6 miesięcy"),
            ("1y", "1 rok"),
            ("5y", "5 lat"),
        ],
    )
}

fn change_setting() -> Setting {
    Setting::choice(
        "change",
        "Zmiana",
        &[
            ("day", "Od poprzedniego zamknięcia"),
            ("window", "Od początku zakresu"),
            ("none", "Brak"),
        ],
    )
}

fn display_setting() -> Setting {
    choice_of(
        "display",
        "Waluta wyświetlania",
        display_currency_options("Waluta giełdy"),
    )
    .describe("Przelicza po dzisiejszym kursie; bez kursu pokazuje walutę giełdy.")
}

/// "▼ 0,47% od poprzedniego zamknięcia (352,79 USD)".
fn stock_change_line(q: &Quote, change: &str, range: &str, currency: Option<&str>) -> String {
    let Some(reference) = q.reference.filter(|r| *r != 0.0 && change != "none") else {
        return String::new();
    };
    let since = if change == "window" && range != "1d" {
        format!("od początku zakresu ({})", range_label(range).unwrap_or(range))
    } else {
        "od poprzedniego zamknięcia".into()
    };
    format!(
        "{} {since} ({})",
        change_text(q.change, 2),
        amount_text(reference, currency, None)
    )
}

/// One ticker's quote in the display currency: Yahoo, then today's rate.
fn quote_task(ticker: String, range: &'static str, window_change: bool, display: String) -> Task<Quote> {
    Box::new(move |cb| {
        stock_quote(&ticker, range, window_change, move |r| match r {
            Ok(q) => convert_quote(q, &display, move |q| cb(Ok(q))),
            Err(e) => cb(Err(e)),
        })
    })
}

fn stock_defaults() -> Map<String, Value> {
    json!({ "ticker": "AAPL", "range": "1d", "display": "original", "change": "day", "chart": "line", "click": "panel", "refresh": "5" })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn stock_key(c: &Map<String, Value>) -> String {
    format!("yahoo:{}:", cfg_or(c, "ticker", "AAPL").trim().to_uppercase())
}

/// The chart panel of the stock tile.
pub fn single_stock_source(ctx: &Ctx) -> ChartSource {
    let c = ctx.config_map();
    let (apply_ctx, applied_ctx) = (ctx.clone(), ctx.clone());
    stock_source(StockSource {
        key: ctx.instance_id().to_string(),
        anchor: tile_anchor(ctx),
        ticker: cfg_or(&c, "ticker", "AAPL").trim().to_string(),
        range: cfg_str(&c, "range"),
        apply: Rc::new(move |r: &str, _: &str| {
            apply_ctx.set_quiet("range", Value::String(r.to_string()));
            if cfg_str(&apply_ctx.config_map(), "change") != "none" {
                apply_ctx.set_quiet("change", Value::String("window".into()));
            }
            apply_ctx.save();
        }),
        applied: Rc::new(move || {
            let c = applied_ctx.config_map();
            applied_range(&cfg_str(&c, "change"), as_stock_range(&cfg_str(&c, "range")))
        }),
    })
}

pub fn stock_chart() -> Definition {
    define(
        Meta {
            kind: "finance-stock",
            name: "Akcja (wykres)",
            description: "Notowanie akcji lub ETF (Yahoo Finance) ze zmianą i wykresem. Bez klucza.",
            category: Category::Finance,
        },
        |ctx| {
            let w = quote_setup(
                ctx,
                Quote {
                    price: 351.13,
                    change: -0.47,
                    series: demo_series(351.13, 48, 2.0),
                    currency: "USD".into(),
                    reference: Some(352.79),
                    ..Default::default()
                },
                Rc::new(|c, cb| {
                    let task = quote_task(
                        cfg_or(c, "ticker", "AAPL"),
                        as_stock_range(&cfg_str(c, "range")),
                        cfg_str(c, "change") == "window",
                        cfg_str(c, "display"),
                    );
                    task(cb)
                }),
                stock_key,
                5.0,
            );
            #[cfg(debug_assertions)]
            if !ctx.is_preview() {
                let ctx = ctx.clone();
                crate::menu::chart_panel::capture_on_start(move || single_stock_source(&ctx));
            }
            w
        },
        |w: &QuoteWidget, ctx, preview| {
            let c = ctx.config_map();
            let st = w.state.get().clone();
            let ticker = cfg_or(&c, "ticker", "AAPL").to_uppercase();
            let currency = shown_currency(&cfg_str(&c, "display"), &st.quote.currency);
            let tip = {
                let (state, ctx, ticker) = (w.state.clone(), ctx.clone(), ticker.clone());
                move || {
                    let s = state.get().clone();
                    let c = ctx.config_map();
                    let q = &s.quote;
                    let currency = shown_currency(&cfg_str(&c, "display"), &q.currency);
                    let cur = currency.clone().unwrap_or_else(|| q.currency.clone());
                    let name = q.name.as_ref().map_or(String::new(), |n| format!(" ({n})"));
                    let mut lines = vec![format!("{ticker}{name}: {}", amount_text(q.price, Some(&cur), None))];
                    let change = stock_change_line(q, &cfg_str(&c, "change"), &cfg_str(&c, "range"), Some(&cur));
                    if !change.is_empty() {
                        lines.push(change);
                    }
                    if q.closed {
                        lines.push("Rynek zamknięty: cena z ostatniej sesji".into());
                    }
                    if cfg_str(&c, "chart") != "none" {
                        lines.push(format!(
                            "Wykres: {}",
                            range_label(&cfg_str(&c, "range")).unwrap_or("dzisiejsza sesja")
                        ));
                    }
                    if let Some(cur) = &currency {
                        lines.push(format!("Przeliczono na {cur} po dzisiejszym kursie (open.er-api.com)"));
                    }
                    lines.push(source_line(&s, "Yahoo Finance, opóźnienie do 15 min"));
                    lines.push(if cfg_str(&c, "click") == "site" {
                        "Kliknij, aby otworzyć w Yahoo Finance".into()
                    } else {
                        "Kliknij, aby otworzyć wykres".into()
                    });
                    lines
                }
            };
            let range = cfg_str(&c, "range");
            let caption = if cfg_str(&c, "change") == "window" && range != "1d" {
                format!(
                    "w zakresie {}",
                    stock_ranges()
                        .iter()
                        .find(|r| r.value == range)
                        .map_or(range.clone(), |r| r.label.clone())
                )
            } else {
                "od zamknięcia".into()
            };
            let on_click = (!preview).then(|| {
                let ctx = ctx.clone();
                Rc::new(chart_click(
                    &cfg_str(&c, "click"),
                    Some(yahoo_url(&ticker)),
                    move || single_stock_source(&ctx),
                )) as Rc<dyn Fn()>
            });
            QuoteTile {
                title: short_ticker(&ticker).to_string(),
                state: st,
                color: "#7b5cff".into(),
                letter: ticker_letter(&ticker),
                prefix: None,
                currency,
                digits: None,
                chart: as_chart(&cfg_str(&c, "chart"), "line"),
                delta: cfg_str(&c, "change") != "none",
                caption: Some(caption),
                tip: shared_tip(tip),
                tip_id: Some(tile_anchor(ctx)),
                preview,
                on_click,
            }
            .build()
        },
    )
    .config(stock_defaults)
    .settings(vec![
        Setting::text("ticker", "Ticker", "AAPL", false).describe("Format Yahoo: AAPL, PETR4.SA, ^BVSP."),
        display_setting(),
        change_setting(),
        chart_setting(),
        range_setting("Zakres").when(|c| cfg_str(c, "chart") != "none" || cfg_str(c, "change") == "window"),
        click_setting(),
        refresh_setting(),
    ])
    .menu(|w: &QuoteWidget, ctx| {
        let mut first = vec![refresh_item(w.refresh.clone())];
        let c2 = ctx.clone();
        first.extend(chart_menu(
            move || single_stock_source(&c2),
            Some(yahoo_url(&cfg_or(&ctx.config_map(), "ticker", "AAPL"))),
        ));
        vec![first]
    })
}

// ---------------------------------------------------------------- watchlist

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WatchState {
    /// The quotes by ticker, in the order they came.
    pub quotes: Vec<(String, Quote)>,
    pub demo: bool,
    pub error: String,
}

impl WatchState {
    fn quote(&self, ticker: &str) -> Option<&Quote> {
        self.quotes.iter().find(|(t, _)| t == ticker).map(|(_, q)| q)
    }
}

pub struct WatchWidget {
    pub state: Store<WatchState>,
    pub refresh: Rc<dyn Fn()>,
}

fn demo_watch() -> Vec<(String, Quote)> {
    let q = |price: f64, change: f64, reference: f64| Quote {
        price,
        change,
        currency: "USD".into(),
        reference: Some(reference),
        ..Default::default()
    };
    vec![
        ("AAPL".into(), q(351.13, -0.47, 352.79)),
        ("MSFT".into(), q(512.4, 0.82, 508.23)),
        ("NVDA".into(), q(188.27, 2.15, 184.31)),
    ]
}

/// One ticker of the watchlist: its own panel, above its own column.
fn watch_source(ctx: &Ctx, ticker: &str) -> ChartSource {
    let c = ctx.config_map();
    let window = cfg_str(&c, "change") == "window";
    let (apply_ctx, applied_ctx) = (ctx.clone(), ctx.clone());
    stock_source(StockSource {
        key: format!("{}:{ticker}", ctx.instance_id()),
        anchor: format!("{}:{ticker}", tile_anchor(ctx)),
        ticker: ticker.to_string(),
        range: if window { cfg_str(&c, "range") } else { "1d".into() },
        apply: Rc::new(move |r: &str, _: &str| {
            apply_ctx.set_quiet("range", Value::String(r.to_string()));
            if cfg_str(&apply_ctx.config_map(), "change") != "none" {
                apply_ctx.set_quiet("change", Value::String("window".into()));
            }
            apply_ctx.save();
        }),
        applied: Rc::new(move || {
            let c = applied_ctx.config_map();
            let change = cfg_str(&c, "change");
            let range = if change == "window" {
                as_stock_range(&cfg_str(&c, "range"))
            } else {
                "1d"
            };
            applied_range(&change, range)
        }),
    })
}

fn watch_defaults() -> Map<String, Value> {
    json!({ "tickers": "AAPL, MSFT, NVDA", "display": "original", "change": "day", "range": "5d", "click": "panel", "refresh": "5" })
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn watch_setup(ctx: &Ctx) -> WatchWidget {
    let state = Store::new(WatchState {
        quotes: demo_watch(),
        demo: true,
        error: String::new(),
    });
    let seq = Rc::new(Cell::new(0u64));
    let load: Rc<dyn Fn(Done)> = {
        let (state, ctx, seq) = (state.clone(), ctx.clone(), seq.clone());
        Rc::new(move |done: Done| {
            seq.set(seq.get() + 1);
            let id = seq.get();
            let c = ctx.config_map();
            let tickers = tickers_of(&cfg_str(&c, "tickers"));
            if tickers.is_empty() {
                return done(Ok(()));
            }
            let window = cfg_str(&c, "change") == "window";
            let range = if window {
                as_stock_range(&cfg_or(&c, "range", "5d"))
            } else {
                "1d"
            };
            let display = cfg_str(&c, "display");
            let tasks: Vec<Task<Quote>> = tickers
                .iter()
                .map(|t| quote_task(t.clone(), range, window, display.clone()))
                .collect();
            let (state, seq) = (state.clone(), seq.clone());
            all_settled(tasks, move |results| {
                if id != seq.get() {
                    return done(Ok(()));
                }
                let mut quotes = Vec::new();
                let mut error: Option<HttpError> = None;
                for (t, r) in tickers.into_iter().zip(results) {
                    match r {
                        Ok(q) => quotes.push((t, q)),
                        Err(e) => {
                            error.get_or_insert(e);
                        }
                    }
                }
                let text = error.as_ref().map_or(String::new(), |e| error_text(e).to_string());
                if quotes.is_empty() {
                    state.update(|s| s.error = text);
                } else {
                    state.update(|s| {
                        s.quotes = quotes;
                        s.demo = false;
                        s.error = text;
                    });
                }
                done(Ok(()));
            });
        })
    };
    let refresh: Rc<dyn Fn()> = {
        let load = load.clone();
        Rc::new(move || {
            invalidate("yahoo:");
            load(Box::new(|_| {}));
        })
    };
    let failed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || !state.get().error.is_empty())
    };
    poll(ctx, load, 5.0, Some(failed), None);
    WatchWidget { state, refresh }
}

fn watch_view(w: &WatchWidget, ctx: &Ctx, preview: bool) -> El {
    let c = ctx.config_map();
    let st = w.state.get().clone();
    let configured = tickers_of(&cfg_str(&c, "tickers"));
    let tickers: Vec<String> = if st.demo {
        st.quotes.iter().map(|(t, _)| t.clone()).collect()
    } else {
        configured.into_iter().filter(|t| st.quote(t).is_some()).collect()
    };
    let show_change = cfg_str(&c, "change") != "none";
    let tip = {
        let (state, ctx, tickers) = (w.state.clone(), ctx.clone(), tickers.clone());
        move || {
            let s = state.get().clone();
            let c = ctx.config_map();
            let mut lines: Vec<String> = tickers
                .iter()
                .filter_map(|t| {
                    let q = s.quote(t)?;
                    let currency =
                        shown_currency(&cfg_str(&c, "display"), &q.currency).unwrap_or_else(|| q.currency.clone());
                    let change = stock_change_line(q, &cfg_str(&c, "change"), &cfg_str(&c, "range"), Some(&currency));
                    Some(format!(
                        "{t}: {}{}{}",
                        amount_text(q.price, Some(&currency), None),
                        if change.is_empty() {
                            String::new()
                        } else {
                            format!(" · {change}")
                        },
                        if q.closed { " · rynek zamknięty" } else { "" }
                    ))
                })
                .collect();
            lines.push(if s.demo {
                "Dane przykładowe (Yahoo Finance jeszcze nie odpowiedział)".into()
            } else {
                "Źródło: Yahoo Finance, opóźnienie do 15 min".into()
            });
            lines.push(if cfg_str(&c, "click") == "site" {
                "Kliknij ticker, aby otworzyć go w Yahoo Finance".into()
            } else {
                "Kliknij ticker, aby otworzyć jego wykres".into()
            });
            lines
        }
    };
    let signed = |change: f64| {
        format!(
            "{}{}%",
            if change >= 0.0 { "+" } else { "−" },
            js_to_fixed(change.abs(), 1).replace('.', ",")
        )
    };
    // Minimal tile: the first ticker's change.
    let lead = tickers.first().and_then(|t| st.quote(t)).cloned();
    let mut tile = Tile::new()
        // AreaChart.
        .icon(crate::menu::fluent_glyph(
            0xe9d2,
            ui::app::icon() as f32 - 4.0,
            ui::BLUE,
        ))
        .gap(4)
        .tip(&tile_anchor(ctx), tip)
        .preview(preview);
    if let Some(l) = &lead {
        tile = tile.value(
            signed(l.change),
            Some(if l.change >= 0.0 { ui::GREEN } else { ui::DANGER }),
        );
    }
    for t in &tickers {
        let Some(q) = st.quote(t) else { continue };
        let up = q.change >= 0.0;
        let currency = shown_currency(&cfg_str(&c, "display"), &q.currency);
        let mut cell = pressable().id(format!("{}:{t}", tile_anchor(ctx))).s(|s| {
            let s = s
                .direction(Dir::Column)
                .gap(0)
                .min_w(62)
                .padding(Sides::y(1.0).left(4.0).right(4.0))
                .radius(4)
                .cursor(if preview { Cursor::Default } else { Cursor::Pointer });
            if preview {
                s
            } else {
                s.hover(StateStyle::new().bg("rgba(var(--ink),0.07)"))
            }
        });
        if !preview {
            let (ctx, ticker) = (ctx.clone(), t.clone());
            cell = cell.on_click(chart_click(&cfg_str(&c, "click"), Some(yahoo_url(t)), move || {
                watch_source(&ctx, &ticker)
            }));
        }
        let mut top = row().s(|s| s.align(Align::Center).gap(4)).child(
            text(short_ticker(t).to_string())
                .s(|s| s.font_size(10).weight(700).fg(ui::MUTED).flex(1).line_height(1.15)),
        );
        if show_change {
            top = top.child(text(signed(q.change)).s(|s| {
                s.font_size(10)
                    .weight(700)
                    .fg(if up { ui::GREEN } else { ui::DANGER })
                    .tabular()
                    .line_height(1.15)
            }));
        }
        let value = match &currency {
            Some(cur) => price_in(q.price, cur, None),
            None => price(q.price, None),
        };
        cell = cell
            .child(top)
            .child(text(value).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular().line_height(1.15)));
        tile = tile.child(cell);
    }
    if tickers.is_empty() || st.demo {
        tile = tile.child(status(st.demo, &st.error));
    }
    tile.build()
}

pub fn watchlist() -> Definition {
    define(
        Meta {
            kind: "finance-watchlist",
            name: "Lista akcji",
            description: "Do 4 tickerów obok siebie z ceną i zmianą (Yahoo Finance). Bez klucza.",
            category: Category::Finance,
        },
        watch_setup,
        watch_view,
    )
    .config(watch_defaults)
    .settings(vec![
        Setting::text("tickers", "Tickery", "AAPL, MSFT, NVDA", false)
            .describe("Oddzielone przecinkami, do 4 (np. PETR4.SA, VALE3.SA)."),
        display_setting(),
        change_setting(),
        range_setting("Zakres zmiany").when(|c| cfg_str(c, "change") == "window"),
        click_setting(),
        refresh_setting(),
    ])
    .menu(|w: &WatchWidget, ctx| {
        let tickers = tickers_of(&cfg_str(&ctx.config_map(), "tickers"));
        let charts: Vec<MenuItem> = tickers
            .iter()
            .flat_map(|t| {
                let (c1, t1, t2) = (ctx.clone(), t.clone(), t.clone());
                [
                    MenuItem::new(&format!("Otwórz wykres {t}"), move || {
                        toggle_chart_panel(watch_source(&c1, &t1))
                    })
                    .icon("\u{E9D2}"),
                    MenuItem::new(&format!("Otwórz witrynę źródła ({t})"), move || {
                        launch(&yahoo_url(&t2))
                    })
                    .icon("star"),
                ]
            })
            .collect();
        vec![charts, vec![refresh_item(w.refresh.clone())]]
    })
}

// ---------------------------------------------------------------- currency

/// Currencies Frankfurter (ECB) publishes: price, change and chart all come from it.
const FX_CODES: [&str; 21] = [
    "BRL", "USD", "EUR", "GBP", "JPY", "CAD", "AUD", "CHF", "MXN", "CNY", "INR", "KRW", "TRY", "ZAR", "SEK", "NOK",
    "DKK", "PLN", "NZD", "SGD", "HKD",
];

/// The amount to convert from what was typed ("1.000,50" → 1000.5); 1 for anything else.
fn amount_of(text: &str) -> f64 {
    let s: String = if text.is_empty() { "1".into() } else { text.to_string() };
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    // Thousands dots: a "." followed by exactly three digits and then a non-digit or the end.
    let chars: Vec<char> = s.chars().collect();
    let mut cleaned = String::new();
    for (i, ch) in chars.iter().enumerate() {
        if *ch == '.' {
            let three = chars.len() >= i + 4 && chars[i + 1..i + 4].iter().all(char::is_ascii_digit);
            let after = chars.get(i + 4).is_none_or(|c| !c.is_ascii_digit());
            if three && after {
                continue;
            }
        }
        cleaned.push(*ch);
    }
    let cleaned = cleaned.replacen(',', ".", 1);
    let n = if cleaned.is_empty() {
        0.0
    } else {
        cleaned.parse::<f64>().unwrap_or(f64::NAN)
    };
    if n.is_finite() && n > 0.0 { n } else { 1.0 }
}

fn fx_change_text(change: &str) -> &'static str {
    match change {
        "7d" => "w ciągu 7 dni",
        "30d" => "w ciągu 30 dni",
        "window" => "od początku wykresu",
        "none" => "",
        _ => "od poprzedniego zamknięcia",
    }
}

fn fx_window_text(window: &str) -> &'static str {
    match window {
        "1w" => "1 tydzień",
        "3m" => "3 miesiące",
        "6m" => "6 miesięcy",
        "1y" => "1 rok",
        "5y" => "5 lat",
        _ => "1 miesiąc",
    }
}

fn as_fx_window(v: &str) -> &'static str {
    match v {
        "1w" => "1w",
        "3m" => "3m",
        "6m" => "6m",
        "1y" => "1y",
        "5y" => "5y",
        _ => "1m",
    }
}

/// The chart panel's ranges for currencies (Frankfurter's time series, one fix per business day).
fn fx_ranges() -> Vec<PanelOption> {
    vec![
        option("1w", "1T"),
        option("1m", "1M"),
        option("3m", "3M"),
        option("6m", "6M"),
        option("1y", "1R"),
        option("5y", "5L"),
    ]
}

fn fx_compares() -> Vec<PanelOption> {
    vec![
        option("none", "Brak"),
        option("previous", "Poprzedni okres"),
        option("year", "Poprzedni rok"),
    ]
}

/// The pair as shown, (base, quote), after "Odwróć parę".
fn pair_shown(c: &Map<String, Value>) -> (String, String) {
    let from = cfg_or(c, "from", "USD").to_uppercase();
    let to = cfg_or(c, "to", "BRL").to_uppercase();
    if c.get("invert") == Some(&Value::Bool(true)) {
        (to, from)
    } else {
        (from, to)
    }
}

fn google_fx_url(c: &Map<String, Value>) -> String {
    let (a, b) = pair_shown(c);
    format!("https://www.google.com/finance/quote/{a}-{b}")
}

fn currency_letter(from: &str) -> String {
    match from {
        "USD" => "$".into(),
        "EUR" => "€".into(),
        "GBP" => "£".into(),
        other => other.chars().next().unwrap_or('?').to_string(),
    }
}

/// "auto" (or nothing) leaves the digits to the price; else that many.
fn decimals_of(c: &Map<String, Value>) -> Option<usize> {
    let d = cfg_str(c, "decimals");
    if d.is_empty() || d == "auto" {
        None
    } else {
        d.parse().ok()
    }
}

/// The chart panel of the currency tile.
pub fn currency_source(ctx: &Ctx) -> ChartSource {
    let c = ctx.config_map();
    let (from, to) = pair_shown(&c);
    let digits = decimals_of(&c);
    let (f1, t1, f2, t2, t3) = (from.clone(), to.clone(), from.clone(), to.clone(), to.clone());
    let (apply_ctx, applied_ctx) = (ctx.clone(), ctx.clone());
    ChartSource {
        key: ctx.instance_id().to_string(),
        anchor: tile_anchor(ctx),
        title: format!("{from}/{to}"),
        brand: ("#0a84ff".into(), currency_letter(&from)),
        mode: Mode::Price,
        ranges: fx_ranges(),
        range: as_fx_window(&cfg_str(&c, "window")).to_string(),
        compares: fx_compares(),
        compare: "none".into(),
        symbol_input: None,
        intraday: None,
        load: Rc::new(move |r, cb| fx_history(&f1, &t1, as_fx_window(r), cb)),
        load_compare: Some(Rc::new(move |r, compare, cb| {
            if compare == "none" {
                return cb(Ok(None));
            }
            let shift = if compare == "year" {
                CompareTo::Year
            } else {
                CompareTo::Previous
            };
            fx_history_before(&f2, &t2, as_fx_window(r), shift, move |h| cb(h.map(Some)));
        })),
        format: Rc::new(move |v, _| price_in(v, &t3, Some(digits.unwrap_or(if v.abs() < 10.0 { 4 } else { 2 })))),
        source: "EBC przez Frankfurter, 1 punkt na dzień roboczy".into(),
        url: Some(google_fx_url(&c)),
        apply: Some(Rc::new(move |r: &str, _: &str| {
            apply_ctx.set_quiet("window", Value::String(r.to_string()));
            if cfg_str(&apply_ctx.config_map(), "change") != "none" {
                apply_ctx.set_quiet("change", Value::String("window".into()));
            }
            apply_ctx.save();
        })),
        applied: Some(Rc::new(move || {
            let c = applied_ctx.config_map();
            applied_range(&cfg_str(&c, "change"), as_fx_window(&cfg_str(&c, "window")))
        })),
        flows: None,
    }
}

fn currency_defaults() -> Map<String, Value> {
    json!({
        "from": "USD", "to": "BRL", "amount": "1", "show": "", "invert": false, "change": "close", "chart": "line",
        "window": "1m", "decimals": "auto", "click": "panel", "refresh": "60"
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn fx_key(_: &Map<String, Value>) -> String {
    "fx".into()
}

pub fn currency() -> Definition {
    let windows: Vec<(String, String)> = fx_ranges()
        .into_iter()
        .map(|r| (r.value.clone(), fx_window_text(&r.value).to_string()))
        .collect();
    define(
        Meta {
            kind: "finance-currency",
            name: "Kurs walut",
            description: "Kurs referencyjny Europejskiego Banku Centralnego między dwiema walutami, ze zmianą i wykresem. Bez klucza.",
            category: Category::Finance,
        },
        |ctx| {
            // Before "Pokaż" existed, an amount other than 1 meant the converted value.
            let c = ctx.config_map();
            if cfg_str(&c, "show").is_empty() {
                let show = if amount_of(&cfg_str(&c, "amount")) == 1.0 { "rate" } else { "amount" };
                ctx.set_quiet("show", Value::String(show.into()));
            }
            let w = quote_setup(
                ctx,
                Quote {
                    price: 5.78,
                    change: 0.42,
                    series: vec![
                        5.43, 5.44, 5.49, 5.47, 5.47, 5.5, 5.52, 5.55, 5.56, 5.62, 5.66, 5.71, 5.76, 5.78,
                    ],
                    currency: "BRL".into(),
                    reference: Some(5.7558),
                    reference_at: Some(now_ms() - DAY_MS),
                    as_of: Some(now_ms()),
                    ..Default::default()
                },
                Rc::new(|c, cb| {
                    let (a, b) = pair_shown(c);
                    fx_series(&a, &b, as_fx_window(&cfg_str(c, "window")), as_fx_change(&cfg_str(c, "change")), cb)
                }),
                fx_key,
                60.0,
            );
            #[cfg(debug_assertions)]
            if !ctx.is_preview() {
                let ctx = ctx.clone();
                crate::menu::chart_panel::capture_on_start(move || currency_source(&ctx));
            }
            w
        },
        |w: &QuoteWidget, ctx, preview| {
            let c = ctx.config_map();
            let st = w.state.get().clone();
            let (from, to) = pair_shown(&c);
            let amount = if cfg_str(&c, "show") == "amount" {
                amount_of(&cfg_str(&c, "amount"))
            } else {
                1.0
            };
            let digits = decimals_of(&c);
            let change = cfg_str(&c, "change");
            let change = if as_fx_change(&change) == crate::services::finance_providers::FxChange::Close {
                "close".to_string()
            } else {
                change
            };
            let amount_label = price(amount, Some(if amount.fract() == 0.0 { 0 } else { 2 }));
            let title = if amount == 1.0 {
                format!("{from}/{to}")
            } else {
                format!("{amount_label} {from}")
            };
            let tip = {
                let (state, ctx) = (w.state.clone(), ctx.clone());
                let (from, to, amount_label, change) = (from.clone(), to.clone(), amount_label.clone(), change.clone());
                move || {
                    let s = state.get().clone();
                    let c = ctx.config_map();
                    let q = &s.quote;
                    let mut lines = vec![format!("1 {from} = {}", price_in(q.price, &to, Some(4)))];
                    if amount != 1.0 {
                        lines.push(format!("{amount_label} {from} = {}", price_in(q.price * amount, &to, Some(2))));
                    }
                    if change != "none"
                        && let Some(r) = q.reference.filter(|r| *r != 0.0)
                    {
                        lines.push(format!(
                            "{} {}: było {}{}",
                            change_text(q.change, 2),
                            fx_change_text(&change),
                            price_in(r, &to, Some(4)),
                            q.reference_at.map_or(String::new(), |at| format!(" ({})", day_label(at)))
                        ));
                    }
                    if cfg_str(&c, "chart") != "none" {
                        lines.push(format!(
                            "Wykres: {}, jeden punkt na dzień roboczy",
                            fx_window_text(&cfg_str(&c, "window"))
                        ));
                    }
                    lines.push(if s.demo {
                        "Dane przykładowe (EBC jeszcze nie odpowiedział)".into()
                    } else if !s.error.is_empty() {
                        format!("Europejski Bank Centralny: {}", s.error)
                    } else {
                        format!(
                            "Źródło: Europejski Bank Centralny, kurs referencyjny z {} (przez Frankfurter)",
                            q.as_of.map_or("dziś".into(), day_label)
                        )
                    });
                    lines.push(if cfg_str(&c, "click") == "site" {
                        "Kliknij, aby otworzyć w Google Finance".into()
                    } else {
                        "Kliknij, aby otworzyć wykres".into()
                    });
                    lines
                }
            };
            let caption = if change == "close" {
                "od zamknięcia".to_string()
            } else {
                fx_change_text(&change).to_string()
            };
            let on_click = (!preview).then(|| {
                let ctx = ctx.clone();
                Rc::new(chart_click(&cfg_str(&c, "click"), Some(google_fx_url(&c)), move || {
                    currency_source(&ctx)
                })) as Rc<dyn Fn()>
            });
            let mut state = st;
            state.quote.price *= amount;
            QuoteTile {
                title,
                state,
                color: "#0a84ff".into(),
                letter: currency_letter(&from),
                prefix: None,
                currency: (amount != 1.0).then(|| to.clone()),
                digits,
                chart: as_chart(&cfg_str(&c, "chart"), "line"),
                delta: change != "none",
                caption: Some(caption),
                tip: shared_tip(tip),
                tip_id: Some(tile_anchor(ctx)),
                preview,
                on_click,
            }
            .build()
        },
    )
    .config(currency_defaults)
    .settings(vec![
        choice_of("from", "Z", currency_options(&FX_CODES)),
        choice_of("to", "Na", currency_options(&FX_CODES)),
        Setting::toggle("invert", "Odwróć parę")
            .describe("Ile wynosi 1 jednostka drugiej waluty w pierwszej (BRL/USD zamiast USD/BRL)."),
        Setting::choice("show", "Pokaż", &[("rate", "Kurs"), ("amount", "Przeliczona kwota")]),
        Setting::text("amount", "Kwota", "100", false)
            .describe("Ile przeliczyć.")
            .when(|c| cfg_str(c, "show") == "amount"),
        Setting::choice(
            "change",
            "Zmiana",
            &[
                ("close", "Od poprzedniego zamknięcia"),
                ("7d", "7 dni"),
                ("30d", "30 dni"),
                ("window", "Od początku wykresu"),
                ("none", "Brak"),
            ],
        )
        .describe(
            "Wszystko pochodzi z kursu referencyjnego EBC, publikowanego raz w dniu roboczym (ok. 16:00 czasu frankfurckiego).",
        ),
        chart_setting(),
        choice_of("window", "Zakres wykresu", windows)
            .when(|c| cfg_str(c, "chart") != "none" || cfg_str(c, "change") == "window"),
        Setting::choice(
            "decimals",
            "Miejsca po przecinku",
            &[("auto", "Automatycznie"), ("0", "0"), ("2", "2"), ("4", "4")],
        ),
        click_setting(),
        refresh_setting(),
    ])
    .menu(|w: &QuoteWidget, ctx| {
        let mut first = vec![refresh_item(w.refresh.clone())];
        let c2 = ctx.clone();
        first.extend(chart_menu(move || currency_source(&c2), Some(google_fx_url(&ctx.config_map()))));
        vec![first]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_and_tickers() {
        assert_eq!(split_pair("BTCUSDT"), Some(("BTC".into(), "USDT".into())));
        assert_eq!(split_pair("ETHBTC"), Some(("ETH".into(), "BTC".into())));
        assert_eq!(split_pair("USDTBRL"), Some(("USDT".into(), "BRL".into())));
        assert_eq!(split_pair("BTC"), None);
        assert_eq!(split_pair("btcusdt"), None);
        assert_eq!(pair_from("sol", "USDT"), "SOLUSDT");
        assert_eq!(pair_from("ETHBTC", "USDT"), "ETHBTC");
        assert_eq!(base_of(""), "BTC");
        assert_eq!(base_of("eth!"), "ETH");
        assert_eq!(
            tickers_of("aapl, msft;nvda  petr4.sa, x"),
            vec!["AAPL", "MSFT", "NVDA", "PETR4.SA"]
        );
        assert_eq!(short_ticker("PETR4.SA"), "PETR4");
        assert_eq!(ticker_letter("^BVSP"), "B");
        assert_eq!(yahoo_url("^BVSP"), "https://finance.yahoo.com/quote/%5EBVSP");
    }

    #[test]
    fn amounts() {
        assert_eq!(amount_of(""), 1.0);
        assert_eq!(amount_of("100"), 100.0);
        assert_eq!(amount_of("1.000,50"), 1000.5);
        assert_eq!(amount_of("2,5"), 2.5);
        assert_eq!(amount_of("1.5"), 1.5);
        assert_eq!(amount_of("0"), 1.0);
        assert_eq!(amount_of("abc"), 1.0);
        assert_eq!(amount_of("1 000"), 1000.0);
    }

    #[test]
    fn change_lines() {
        let q = Quote {
            price: 351.13,
            change: -0.47,
            reference: Some(352.79),
            ..Default::default()
        };
        assert_eq!(
            stock_change_line(&q, "day", "1d", Some("USD")),
            "▼ 0,47% od poprzedniego zamknięcia (352,79\u{a0}USD)"
        );
        assert!(stock_change_line(&q, "window", "5d", None).contains("od początku zakresu (5 dni)"));
        assert_eq!(stock_change_line(&q, "none", "1d", None), "");
        assert_eq!(shown_currency("BRL", "brl"), Some("BRL".into()));
        assert_eq!(shown_currency("original", "USD"), None);
    }
}
