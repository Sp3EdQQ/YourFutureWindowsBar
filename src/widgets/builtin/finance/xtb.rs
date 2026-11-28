//! The XTB account tile: the account's value from xStation 5's export (`services::xtb`), its open
//! positions valued live at Yahoo Finance's prices, today's change and a line of the account over
//! the chosen range; the chart panel draws the account (and the money put in) over any range.
//!
//! XTB has no API for its clients any more (xAPI closed on 14 March 2025): the tile reads the
//! newest export and picks up a newer one within half a minute of it being saved.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::shared::{
    BIG_BADGE, TITLE_ROW, as_chart, badge, badge_rows, cfg_on, cfg_or, cfg_str, change_text, chart_click, chart_menu,
    chart_row, chart_setting, choice_of, click_setting, delta, moment_label, one_row, poll, refresh_item,
    refresh_setting, tile_anchor, tile_title,
};
use crate::menu::MenuItem;
use crate::menu::chart_panel::{Applied, ChartSource, Mode, PanelOption, option};
use crate::net::http::HttpError;
use crate::net::remote::Done;
use crate::rt;
use crate::services::clock::now_ms;
use crate::services::finance_providers::{
    Cb, DAY_MS, History, MoneyFormat, Point, cached, error_text, invalidate, money, price_in,
};
use crate::services::xtb::{
    Export, Loaded, Mover, Tickers, Valuation, as_range, find_export, intraday, load, parse_overrides, read_export,
    tickers_of, valuation,
};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, row, text};
use crate::util::js_to_fixed;
use crate::widgets::ui::{Tile, compact_view, sparkline};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, SettingKind, define};

const COLOR: &str = "#d6262e";
const LETTER: &str = "X";
const XSTATION: &str = "https://xstation5.xtb.com/";
const SOURCE: &str = "Eksport xStation 5 + Yahoo Finance";
const DELAY: &str = "notowania do 15 min opóźnienia";
/// How often the file (or a newer export beside it) is looked for.
const FILE_CHECK_MS: u64 = 30_000;

#[derive(Clone, Default)]
pub struct XtbState {
    /// The export in use, its path and when the file changed.
    export: Option<Rc<Export>>,
    path: String,
    stamp: f64,
    /// Why the file could not be read ("" = fine).
    file_error: String,
    /// The account now, and its line over the tile's range.
    valuation: Option<Valuation>,
    series: Vec<f64>,
    /// Why prices could not be read ("" = fine).
    error: String,
}

pub struct XtbWidget {
    state: Store<XtbState>,
    refresh: Rc<dyn Fn()>,
}

fn defaults() -> Map<String, Value> {
    json!({
        "file": "",
        "newest": true,
        "label": "",
        "show": "equity",
        "change": "day",
        "chart": "line",
        "range": "1d",
        "compare": "none",
        "currency": "auto",
        "symbols": "",
        "hide": false,
        "click": "panel",
        "refresh": "5",
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

/// The account's currency: the setting, else what the export says, else the złoty.
fn account_currency(c: &Map<String, Value>, export: Option<&Export>) -> String {
    let own = cfg_str(c, "currency").to_uppercase();
    if own.len() == 3 && own.bytes().all(|b| b.is_ascii_uppercase()) {
        return own;
    }
    export
        .map(|e| e.currency.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "PLN".into())
}

fn label_of(c: &Map<String, Value>) -> String {
    cfg_or(c, "label", "XTB").trim().to_string()
}

/// The export priced over `range`, shared by the tile and its chart panel for a minute. A load
/// that priced nothing (no connection) is an error, so it is not kept.
fn load_cached(
    state: &XtbState,
    c: &Map<String, Value>,
    range: &str,
    done: impl FnOnce(Result<Rc<Loaded>, HttpError>) + 'static,
) {
    let Some(export) = state.export.clone() else {
        return done(Err(HttpError {
            status: 0,
            message: "brak eksportu".into(),
        }));
    };
    let symbols = cfg_str(c, "symbols");
    let tickers = Rc::new(tickers_of(&export, &parse_overrides(&symbols)));
    let currency = account_currency(c, Some(&export));
    let range = as_range(range);
    let key = format!("xtb:{}:{}:{range}:{currency}:{symbols}", state.path, state.stamp);
    cached(
        &key,
        60_000.0,
        move |cb: Cb<Rc<Loaded>>| {
            load(export, tickers, currency, range, move |l| match l.error.clone() {
                Some(e) => cb(Err(e)),
                None => cb(Ok(Rc::new(l))),
            })
        },
        done,
    );
}

/// What the file check found.
enum Found {
    Nothing,
    Same,
    Read(String, f64, Result<Box<Export>, String>),
}

/// Looks for the export and hands `changed` to its callback.
type Check = Rc<dyn Fn(Box<dyn FnOnce(bool)>)>;

fn setup(ctx: &Ctx) -> XtbWidget {
    let state = Store::new(XtbState::default());
    if ctx.is_preview() {
        return XtbWidget {
            state,
            refresh: Rc::new(|| {}),
        };
    }
    // Looks for the export (on a worker) and reads it when it is new or changed; `then(changed)`.
    let busy = Rc::new(Cell::new(false));
    let check: Check = {
        let (ctx, state, busy) = (ctx.clone(), state.clone(), busy.clone());
        Rc::new(move |then: Box<dyn FnOnce(bool)>| {
            if busy.get() {
                return then(false);
            }
            busy.set(true);
            let c = ctx.config_map();
            let file = cfg_str(&c, "file");
            let newest = cfg_on(&c, "newest");
            let fallback = if file.trim().is_empty() {
                super::super::stacks::downloads_folder()
            } else {
                String::new()
            };
            let (known, stamp) = state.with(|s| (s.path.clone(), s.stamp));
            let (state, busy) = (state.clone(), busy.clone());
            let chosen = !file.trim().is_empty();
            rt::spawn(
                move || match find_export(&file, newest, &fallback) {
                    None => Found::Nothing,
                    Some((p, m)) if p.to_string_lossy() == known && m == stamp => Found::Same,
                    Some((p, m)) => {
                        let read = read_export(&p).map(Box::new);
                        Found::Read(p.to_string_lossy().into_owned(), m, read)
                    }
                },
                move |found| {
                    busy.set(false);
                    match found {
                        Found::Same => then(false),
                        Found::Nothing => {
                            let error = if chosen { "nie znaleziono pliku" } else { "" };
                            let changed = state.with(|s| s.export.is_some() || s.file_error != error);
                            if changed {
                                state.update(|s| {
                                    *s = XtbState {
                                        file_error: error.into(),
                                        ..Default::default()
                                    }
                                });
                            }
                            then(changed)
                        }
                        Found::Read(path, stamp, read) => {
                            state.update(|s| {
                                s.path = path;
                                s.stamp = stamp;
                                s.error.clear();
                                match read {
                                    Ok(export) => {
                                        s.export = Some(Rc::new(*export));
                                        s.file_error.clear();
                                    }
                                    Err(e) => {
                                        s.export = None;
                                        s.valuation = None;
                                        s.series.clear();
                                        s.file_error = e;
                                    }
                                }
                            });
                            then(true)
                        }
                    }
                },
            );
        })
    };
    // Prices the export: today's valuation, then the tile's line over its range.
    let seq = Rc::new(Cell::new(0u64));
    let price: Rc<dyn Fn(Done)> = {
        let (ctx, state, seq) = (ctx.clone(), state.clone(), seq.clone());
        Rc::new(move |done: Done| {
            let snapshot = state.get().clone();
            let Some(export) = snapshot.export.clone() else {
                return done(Ok(()));
            };
            seq.set(seq.get() + 1);
            let id = seq.get();
            let c = ctx.config_map();
            let range = as_range(&cfg_str(&c, "range"));
            let line = as_chart(&cfg_str(&c, "chart"), "line") != "none";
            let (state, seq) = (state.clone(), seq.clone());
            let (snap, conf) = (snapshot.clone(), c.clone());
            load_cached(&snap, &conf, "1d", move |r| {
                if id != seq.get() {
                    return done(Ok(()));
                }
                let currency = account_currency(&c, Some(&export));
                let (v, points, error) = match r {
                    Ok(l) => (l.valuation.clone(), l.points.clone(), String::new()),
                    Err(e) => {
                        let tickers: Tickers = tickers_of(&export, &parse_overrides(&cfg_str(&c, "symbols")));
                        let v = valuation(&export, &tickers, &HashMap::new(), &currency);
                        (v, Vec::new(), error_text(&e).to_string())
                    }
                };
                state.update(|s| {
                    s.valuation = Some(v);
                    s.error = error;
                    if range == "1d" {
                        s.series = points.iter().map(|p| p.v).collect();
                    }
                });
                if range == "1d" || !line {
                    return done(Ok(()));
                }
                load_cached(&snapshot, &c, range, move |r| {
                    if id == seq.get()
                        && let Ok(l) = r
                    {
                        state.update(|s| s.series = l.points.iter().map(|p| p.v).collect());
                    }
                    done(Ok(()))
                });
            });
        })
    };
    let load_all: Rc<dyn Fn(Done)> = {
        let (check, price) = (check.clone(), price.clone());
        Rc::new(move |done: Done| {
            let price = price.clone();
            check(Box::new(move |_| price(done)))
        })
    };
    let failed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || !state.get().error.is_empty())
    };
    let closed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || state.get().valuation.as_ref().is_some_and(|v| v.closed))
    };
    poll(ctx, load_all.clone(), 5.0, Some(failed), Some(closed));
    {
        let (check, price) = (check.clone(), price.clone());
        ctx.every(FILE_CHECK_MS, move || {
            let price = price.clone();
            check(Box::new(move |changed| {
                if changed {
                    price(Box::new(|_| {}));
                }
            }))
        });
    }
    let refresh: Rc<dyn Fn()> = {
        let state = state.clone();
        Rc::new(move || {
            invalidate("xtb:");
            invalidate("yahoo:");
            // Read the file again too.
            state.update(|s| s.stamp = -1.0);
            load_all(Box::new(|_| {}));
        })
    };
    XtbWidget { state, refresh }
}

// ---------------------------------------------------------------- texts

/// "+1 234,56 zł" / "−40,00 zł".
fn signed_money(v: f64, currency: &str) -> String {
    format!(
        "{}{}",
        if v >= 0.0 { "+" } else { "−" },
        money(v.abs(), currency, MoneyFormat::Full)
    )
}

/// The tile's value: a short amount ("48 210 zł", "+412 zł"), or dots when amounts are hidden.
fn short_money(v: f64, currency: &str, signed: bool, hide: bool) -> String {
    if hide {
        return "•••".into();
    }
    let amount = price_in(v.abs(), currency, None);
    match (signed, v < 0.0) {
        (true, false) => format!("+{amount}"),
        (_, true) => format!("−{amount}"),
        _ => amount,
    }
}

fn pct_text(v: f64) -> String {
    format!(
        "{}{}%",
        if v >= 0.0 { "+" } else { "−" },
        js_to_fixed(v.abs(), 2).replace('.', ",")
    )
}

/// What the tile shows ("show") and the change beside it ("change").
struct Figures {
    value: String,
    change: Option<f64>,
    up: bool,
}

fn figures(v: &Valuation, c: &Map<String, Value>) -> Figures {
    let hide = c.get("hide") == Some(&Value::Bool(true));
    let cur = &v.currency;
    let (value, sign) = match cfg_str(c, "show").as_str() {
        "profit" => match v.total_profit() {
            Some(p) => (short_money(p, cur, true, hide), p),
            None => (short_money(v.open_profit, cur, true, hide), v.open_profit),
        },
        "today" => (short_money(v.day_change(), cur, true, hide), v.day_change()),
        "open" => (short_money(v.open_profit, cur, true, hide), v.open_profit),
        _ => (short_money(v.equity, cur, false, hide), v.day_change()),
    };
    let change = match cfg_str(c, "change").as_str() {
        "none" => None,
        "total" => v.total_percent().or(Some(v.day_percent())),
        _ => Some(v.day_percent()),
    };
    Figures {
        value,
        up: change.unwrap_or(sign) >= 0.0,
        change,
    }
}

fn mover_text(m: &Mover, currency: &str, hide: bool) -> String {
    let amount = if hide {
        String::new()
    } else {
        format!(" ({})", signed_money(m.change, currency))
    };
    format!("{} {}{amount}", m.symbol, change_text(m.percent, 1))
}

/// The hover tip: the account now, what moved today, where the numbers come from.
fn tip_lines(st: &XtbState, c: &Map<String, Value>) -> Vec<String> {
    let hide = c.get("hide") == Some(&Value::Bool(true));
    let m = |v: f64, cur: &str| {
        if hide {
            "•••".to_string()
        } else {
            money(v, cur, MoneyFormat::Full)
        }
    };
    let sm = |v: f64, cur: &str| {
        if hide {
            "•••".to_string()
        } else {
            signed_money(v, cur)
        }
    };
    let mut lines = Vec::new();
    let Some(export) = st.export.as_ref() else {
        if !st.file_error.is_empty() {
            lines.push(format!("Eksport XTB: {}", st.file_error));
            if !st.path.is_empty() {
                lines.push(st.path.clone());
            }
        } else {
            lines.push("Dane przykładowe: nie wskazano eksportu konta XTB".into());
        }
        lines.push("W xStation 5: Historia konta → Eksport (Excel .xlsx), zakres od założenia konta.".into());
        lines.push(
            "Wskaż plik w ustawieniach kafelka; bez tego kafelek bierze najnowszy account_*.xlsx z Pobranych.".into(),
        );
        return lines;
    };
    let v = st.valuation.clone().unwrap_or_else(|| {
        let tickers = tickers_of(export, &parse_overrides(&cfg_str(c, "symbols")));
        valuation(export, &tickers, &HashMap::new(), &account_currency(c, Some(export)))
    });
    let cur = v.currency.clone();
    let account = if export.account.is_empty() {
        String::new()
    } else {
        format!(" · konto {}", export.account)
    };
    lines.push(format!("{}{account} ({cur})", label_of(c)));
    lines.push(format!("Wartość konta: {}", m(v.equity, &cur)));
    if st.valuation.is_some() {
        lines.push(format!(
            "Dziś: {} ({}) od poprzedniego zamknięcia",
            change_text(v.day_percent(), 2),
            sm(v.day_change(), &cur)
        ));
    }
    lines.push(format!(
        "Gotówka: {} · pozycje: {} ({} w {} instr.)",
        m(v.cash, &cur),
        m(v.positions, &cur),
        v.count,
        v.instruments
    ));
    lines.push(format!("Zysk otwartych pozycji: {}", sm(v.open_profit, &cur)));
    if let (Some(d), Some(p)) = (v.deposits, v.total_profit()) {
        let rate = v
            .total_percent()
            .map_or(String::new(), |r| format!(" ({})", pct_text(r)));
        lines.push(format!(
            "Wpłaty netto: {} · zysk całkowity: {}{rate}",
            m(d, &cur),
            sm(p, &cur)
        ));
    }
    if !v.movers.is_empty() {
        let top: Vec<String> = v.movers.iter().take(3).map(|x| mover_text(x, &cur, hide)).collect();
        lines.push(format!("Dziś najwięcej: {}", top.join(", ")));
    }
    if v.closed {
        lines.push("Rynki zamknięte: ceny z ostatniej sesji".into());
    }
    if !v.unpriced.is_empty() {
        lines.push(format!("Wartość z eksportu (brak notowań): {}", v.unpriced.join(", ")));
    }
    if !export.has_cash {
        lines.push("Eksport bez operacji gotówkowych: wartość bez gotówki".into());
    }
    if export.currency.is_empty() && cfg_str(c, "currency").len() != 3 {
        lines.push(format!("Waluta konta nieznana z pliku: przyjęto {cur} (ustawienia)"));
    }
    if !st.error.is_empty() {
        lines.push(format!("Notowania: {}", st.error));
    }
    let when = if st.stamp > 0.0 {
        format!(" ({})", moment_label(st.stamp))
    } else {
        String::new()
    };
    lines.push(format!("Eksport: {}{when}", export.file));
    lines.push(format!("Źródło: {SOURCE} ({DELAY})"));
    lines.push(if cfg_str(c, "click") == "site" {
        "Kliknij, aby otworzyć xStation 5".into()
    } else {
        "Kliknij, aby otworzyć wykres konta".into()
    });
    lines
}

// ---------------------------------------------------------------- demo

fn demo_valuation() -> Valuation {
    Valuation {
        currency: "PLN".into(),
        equity: 48_210.55,
        prev_equity: 47_808.45,
        cash: 1_234.0,
        positions: 46_976.55,
        open_profit: 3_210.0,
        deposits: Some(40_000.0),
        count: 12,
        instruments: 9,
        movers: vec![
            Mover {
                symbol: "CDR.PL".into(),
                change: 120.0,
                percent: 3.2,
            },
            Mover {
                symbol: "PKN.PL".into(),
                change: -40.0,
                percent: -1.1,
            },
        ],
        ..Default::default()
    }
}

/// A gently rising demo account over `range`, ending at the demo value.
fn demo_points(range: &str) -> Vec<Point> {
    let now = now_ms();
    let (days, n): (f64, usize) = match range {
        "1d" => (1.0, 80),
        "5d" => (5.0, 90),
        "1mo" => (31.0, 22),
        "3mo" => (92.0, 64),
        "6mo" => (183.0, 126),
        "1y" => (365.0, 250),
        _ => (730.0, 104),
    };
    let last = demo_valuation().equity;
    (0..n)
        .map(|i| {
            let f = i as f64 / (n - 1) as f64;
            let wave = 0.004 * (f * 9.0 + 1.3).sin() + 0.002 * (f * 23.0).sin();
            let v = last * (1.0 - 0.06 * days.sqrt() / 20.0 * (1.0 - f) + wave);
            Point {
                at: now - (1.0 - f) * days * DAY_MS,
                v: if i == n - 1 { last } else { v },
            }
        })
        .collect()
}

// ---------------------------------------------------------------- chart panel

fn ranges() -> Vec<PanelOption> {
    vec![
        option("1d", "1D"),
        option("5d", "5D"),
        option("1mo", "1M"),
        option("3mo", "3M"),
        option("6mo", "6M"),
        option("1y", "1R"),
        option("max", "Max"),
    ]
}

fn history_of(points: Vec<Point>, currency: &str, demo: bool) -> Result<History, HttpError> {
    let Some(last) = points.last() else {
        return Err(HttpError {
            status: 404,
            message: "XTB 404".into(),
        });
    };
    Ok(History {
        as_of: last.at,
        points,
        currency: currency.to_string(),
        name: None,
        demo,
    })
}

/// The chart panel of the tile: the account over a range, and the money put in to compare.
pub fn xtb_source(ctx: &Ctx, state: &Store<XtbState>) -> ChartSource {
    let c = ctx.config_map();
    let snapshot = state.get().clone();
    let export = snapshot.export.clone();
    let currency = account_currency(&c, export.as_deref());
    let demo = export.is_none();
    let has_flows = export.as_ref().is_none_or(|e| e.net_deposits().is_some());
    let title = match export.as_ref().filter(|e| !e.account.is_empty()) {
        Some(e) => format!("{} · {}", label_of(&c), e.account),
        None => label_of(&c),
    };
    let mut compares = vec![option("none", "Brak")];
    if has_flows {
        compares.push(option("deposits", "Wpłaty netto"));
    }
    let compare = cfg_or(&c, "compare", "none");
    let compare = if compares.iter().any(|o| o.value == compare) {
        compare
    } else {
        "none".into()
    };
    let main = {
        let (snapshot, c, currency) = (snapshot.clone(), c.clone(), currency.clone());
        Rc::new(move |range: &str, cb: crate::menu::chart_panel::HistoryCb| {
            if snapshot.export.is_none() {
                return cb(history_of(demo_points(range), "PLN", true));
            }
            let currency = currency.clone();
            load_cached(&snapshot, &c, range, move |r| {
                cb(r.and_then(|l| history_of(l.points.clone(), &currency, false)))
            })
        })
    };
    let other = {
        let (snapshot, c, currency) = (snapshot.clone(), c.clone(), currency.clone());
        Rc::new(
            move |range: &str, compare: &str, cb: crate::menu::chart_panel::CompareCb| {
                if compare != "deposits" {
                    return cb(Ok(None));
                }
                if snapshot.export.is_none() {
                    let points = demo_points(range)
                        .into_iter()
                        .map(|p| Point { at: p.at, v: 40_000.0 })
                        .collect();
                    return cb(history_of(points, "PLN", true).map(Some));
                }
                let currency = currency.clone();
                load_cached(&snapshot, &c, range, move |r| {
                    cb(r.and_then(|l| history_of(l.deposits.clone(), &currency, false))
                        .map(Some))
                })
            },
        )
    };
    let flows =
        export.map(|e| Rc::new(move |a: f64, b: f64| e.flows_between(a, b)) as crate::menu::chart_panel::FlowsFn);
    let (apply_ctx, applied_ctx) = (ctx.clone(), ctx.clone());
    ChartSource {
        key: ctx.instance_id().to_string(),
        anchor: tile_anchor(ctx),
        title,
        brand: (COLOR.into(), LETTER.into()),
        mode: Mode::Price,
        ranges: ranges(),
        range: as_range(&cfg_str(&c, "range")).to_string(),
        compares,
        compare,
        symbol_input: None,
        intraday: Some(Rc::new(intraday)),
        load: main,
        load_compare: Some(other),
        format: Rc::new(|v, currency| money(v, currency, MoneyFormat::Full)),
        source: if demo {
            "dane przykładowe: wskaż eksport xStation 5 w ustawieniach".into()
        } else {
            SOURCE.into()
        },
        url: Some(XSTATION.into()),
        apply: Some(Rc::new(move |range: &str, compare: &str| {
            apply_ctx.set_quiet("range", Value::String(range.to_string()));
            apply_ctx.set_quiet("compare", Value::String(compare.to_string()));
            apply_ctx.save();
        })),
        applied: Some(Rc::new(move || {
            let c = applied_ctx.config_map();
            Applied {
                range: as_range(&cfg_str(&c, "range")).to_string(),
                compare: Some(cfg_or(&c, "compare", "none")),
            }
        })),
        flows,
    }
}

// ---------------------------------------------------------------- tile

fn view(w: &XtbWidget, ctx: &Ctx, preview: bool) -> El {
    let c = ctx.config_map();
    let st = w.state.get().clone();
    let demo = st.export.is_none();
    let v = match (&st.export, &st.valuation) {
        (Some(_), Some(v)) => v.clone(),
        (Some(e), None) => {
            let tickers = tickers_of(e, &parse_overrides(&cfg_str(&c, "symbols")));
            valuation(e, &tickers, &HashMap::new(), &account_currency(&c, Some(e)))
        }
        _ => demo_valuation(),
    };
    let series: Vec<f64> = if demo || st.series.len() < 2 {
        if demo {
            demo_points(as_range(&cfg_str(&c, "range")))
                .iter()
                .map(|p| p.v)
                .collect()
        } else {
            Vec::new()
        }
    } else {
        st.series.clone()
    };
    let f = figures(&v, &c);
    let color = if f.up { ui::GREEN } else { ui::DANGER };
    let chart = as_chart(&cfg_str(&c, "chart"), "line");
    let error = if !st.file_error.is_empty() {
        "błąd pliku".to_string()
    } else {
        st.error.clone()
    };
    let title = label_of(&c);
    let tip = {
        let (state, ctx) = (w.state.clone(), ctx.clone());
        move || tip_lines(&state.get(), &ctx.config_map())
    };
    let on_click: Option<Rc<dyn Fn()>> = (!preview).then(|| {
        let (ctx, state) = (ctx.clone(), w.state.clone());
        Rc::new(chart_click(&cfg_str(&c, "click"), Some(XSTATION.into()), move || {
            xtb_source(&ctx, &state)
        })) as Rc<dyn Fn()>
    });
    let finish = |mut tile: Tile| {
        tile = tile.tip(&tile_anchor(ctx), tip.clone());
        if let Some(f) = on_click.clone() {
            tile = tile.on_click(move || f());
        }
        tile.preview(preview).build()
    };
    // Compact (side-edge column): the badge, the value and the change under it.
    if compact_view(preview) {
        let mut tile = Tile::new()
            .icon(badge(COLOR, LETTER, Some(ui::app::icon() as f32)))
            .value(f.value.clone(), f.change.map(|_| color))
            .child(badge(COLOR, LETTER, Some(BIG_BADGE)))
            .child(text(f.value.clone()).s(|s| s.font_size(11).weight(700).fg(ui::TEXT).tabular()));
        if let Some(ch) = f.change {
            tile = tile.child(text(change_text(ch, 1)).s(|s| s.font_size(9).weight(700).fg(color).tabular()));
        }
        return finish(tile);
    }
    let one = one_row();
    let mut head = row().s(|s| s.align(Align::Center).gap(6).h(TITLE_ROW));
    if one {
        head = head.child(badge(COLOR, LETTER, None));
    }
    head = head.child(tile_title(&title, demo, &error));
    if let (true, Some(ch)) = (one, f.change) {
        head = head.child(delta(ch, Some(1), true));
    }
    head = head.child(text(f.value.clone()).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular()));
    let mut rows = vec![head];
    if !one && (chart != "none" || f.change.is_some()) {
        let w = if f.change.is_some() { 86.0 } else { 140.0 };
        let h = chart_row();
        let graph = match chart {
            "none" => text(match cfg_str(&c, "change").as_str() {
                "total" => "od wpłat",
                _ => "dziś",
            })
            .s(|s| s.font_size(10).fg(ui::MUTED)),
            "bars" => super::shared::bars(&series, w, h - 2.0, color, true),
            _ => sparkline(&series, w, h, color),
        };
        let mut r = row().s(|s| s.align(Align::Center).gap(6).h(h)).child(graph);
        if let Some(ch) = f.change {
            r = r.child(delta(ch, Some(2), false));
        }
        rows.push(r);
    }
    let mut tile = Tile::new()
        .width(if one { 176 } else { 190 })
        .child(badge_rows(COLOR, LETTER, rows));
    if !one {
        tile = tile.lead_round();
    }
    finish(tile)
}

fn settings() -> Vec<Setting> {
    vec![
        Setting {
            key: "file",
            label: "Plik eksportu".into(),
            description: Some(
                "xStation 5 → Historia konta → Eksport (Excel .xlsx), zakres od założenia konta. Bez pliku: najnowszy account_*.xlsx z Pobranych."
                    .into(),
            ),
            kind: SettingKind::File {
                filters: vec![("Eksport xStation 5 (.xlsx)".into(), vec!["xlsx".into()])],
            },
            when: None,
        },
        Setting::toggle("newest", "Najnowszy eksport z tego folderu")
            .describe("Po kolejnym eksporcie tego konta kafelek sam weźmie nowszy plik."),
        Setting::text("label", "Nazwa", "XTB", false),
        Setting::choice(
            "show",
            "Pokazuj",
            &[
                ("equity", "Wartość konta"),
                ("today", "Zmiana dziś (kwota)"),
                ("profit", "Zysk całkowity (wartość − wpłaty)"),
                ("open", "Zysk otwartych pozycji"),
            ],
        ),
        Setting::choice(
            "change",
            "Zmiana",
            &[("day", "Od poprzedniego zamknięcia"), ("total", "Od wpłat (stopa zwrotu)"), ("none", "Brak")],
        ),
        chart_setting(),
        Setting::choice(
            "range",
            "Zakres wykresu",
            &[
                ("1d", "Dziś"),
                ("5d", "5 dni"),
                ("1mo", "1 miesiąc"),
                ("3mo", "3 miesiące"),
                ("6mo", "6 miesięcy"),
                ("1y", "1 rok"),
                ("max", "Od założenia konta"),
            ],
        )
        .when(|c| cfg_str(c, "chart") != "none"),
        choice_of(
            "currency",
            "Waluta konta",
            [("auto", "Z pliku"), ("PLN", "PLN"), ("EUR", "EUR"), ("USD", "USD"), ("GBP", "GBP"), ("CZK", "CZK"), ("HUF", "HUF"), ("RON", "RON")]
                .iter()
                .map(|(v, l)| (v.to_string(), l.to_string()))
                .collect(),
        )
        .describe("Gdy eksport jej nie podaje. Pozycje w innych walutach są przeliczane po dzisiejszym kursie."),
        Setting::text("symbols", "Symbole Yahoo", "BRKB.US=BRK-B; XYZ.PL=XYZ.WA", false)
            .describe("Gdy notowanie się nie wczytuje: symbol XTB = symbol Yahoo Finance."),
        Setting::toggle("hide", "Ukryj kwoty").describe("Na kafelku i w podpowiedzi tylko procenty (np. przy udostępnianiu ekranu)."),
        click_setting(),
        refresh_setting(),
    ]
}

/// Asks for the export with the system Open dialog and keeps it.
fn pick_file(ctx: &Ctx) {
    let filters = vec![("Eksport xStation 5 (.xlsx)".to_string(), vec!["xlsx".to_string()])];
    if let Some(path) = crate::native::file_dialog::open_file_dialog(None, "Eksport historii konta XTB", &filters) {
        ctx.set("file", Value::String(path));
    }
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "finance-xtb",
            name: "Konto XTB",
            description: "Wartość konta XTB i dzisiejsza zmiana z eksportu xStation 5 (.xlsx), wycenione na bieżąco (Yahoo Finance), z wykresem konta.",
            category: Category::Finance,
        },
        setup,
        view,
    )
    .config(defaults)
    .settings(settings())
    .menu(|w: &XtbWidget, ctx| {
        let mut first = vec![refresh_item(w.refresh.clone())];
        let (c2, s2) = (ctx.clone(), w.state.clone());
        first.extend(chart_menu(move || xtb_source(&c2, &s2), Some(XSTATION.into())));
        let c3 = ctx.clone();
        first.push(MenuItem::new("Wskaż plik eksportu…", move || pick_file(&c3)).icon("folder"));
        vec![first]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(pairs: Value) -> Map<String, Value> {
        let mut c = defaults();
        if let Value::Object(o) = pairs {
            c.extend(o);
        }
        c
    }

    #[test]
    fn figures_and_texts() {
        let v = demo_valuation();
        let f = figures(&v, &config(json!({})));
        assert_eq!(f.value, "48\u{a0}211\u{a0}zł");
        assert!(f.up);
        assert!((f.change.unwrap() - 0.841).abs() < 0.01);
        let f = figures(&v, &config(json!({ "show": "today", "change": "total" })));
        assert_eq!(f.value, "+402,10\u{a0}zł");
        assert!((f.change.unwrap() - 20.53).abs() < 0.01);
        let f = figures(&v, &config(json!({ "show": "profit", "hide": true })));
        assert_eq!(f.value, "•••");
        assert_eq!(signed_money(-40.0, "PLN"), "−40,00\u{a0}zł");
        assert_eq!(account_currency(&config(json!({})), None), "PLN");
        assert_eq!(account_currency(&config(json!({ "currency": "EUR" })), None), "EUR");
        let st = XtbState::default();
        let lines = tip_lines(&st, &config(json!({})));
        assert!(lines[0].starts_with("Dane przykładowe"));
        assert!(lines.iter().any(|l| l.contains("kafelek")), "{lines:?}");
        assert_eq!(demo_points("1mo").len(), 22);
        assert_eq!(demo_points("1d").last().unwrap().v, v.equity);
    }
}

#[cfg(test)]
mod live {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::WidgetInstance;
    use crate::menu::chart_panel::{hover_fraction, set_chart_source};
    use crate::services::finance_providers::civil_days;
    use crate::services::xlsx::Cell;
    use crate::services::xlsx::tests::workbook;
    use crate::widgets::host::mount_widget;
    use crate::widgets::register_widget;

    fn t(s: &str) -> Cell {
        Cell::Text(s.into())
    }
    fn n(v: f64) -> Cell {
        Cell::Num(v)
    }
    fn at(y: i64, m: i64, d: i64, h: f64) -> Cell {
        n(civil_days(y, m - 1, d) as f64 + 25_569.0 + h / 24.0)
    }

    /// A PLN account in the newer layout: Polish and foreign shares, a closed position, a CFD.
    fn write_sample(path: &Path) {
        let top = |title: &str| vec![vec![t("Account number"), t("1234567")], vec![t(title)], vec![], vec![]];
        let mut closed = top("Closed Positions");
        closed.push(
            [
                "Instrument",
                "Ticker",
                "Category",
                "Type",
                "Volume",
                "Open Price",
                "Open Time (UTC)",
                "Close Price",
                "Close Time (UTC)",
                "Product",
                "Profit/Loss",
                "Purchase Value",
                "Sale Value",
            ]
            .map(t)
            .to_vec(),
        );
        closed.push(vec![
            t("PKO BP"),
            t("PKO.PL"),
            t("STOCK"),
            t("BUY"),
            n(50.0),
            n(45.0),
            at(2025, 1, 20, 9.0),
            n(60.0),
            at(2025, 9, 15, 13.0),
            t("My Trades"),
            n(750.0),
            n(2250.0),
            n(3000.0),
        ]);
        let mut cash = top("Cash Operations");
        cash.push(
            [
                "Type",
                "Instrument",
                "Ticker",
                "Category",
                "Time",
                "Amount",
                "ID",
                "Comment",
            ]
            .map(t)
            .to_vec(),
        );
        for (kind, ticker, time, amount) in [
            ("Deposit", "", at(2025, 1, 10, 10.0), 30_000.0),
            ("Stock purchase", "CDR.PL", at(2025, 1, 15, 9.5), -4_600.0),
            ("Stock purchase", "PKO.PL", at(2025, 1, 20, 9.0), -2_250.0),
            ("Stock purchase", "PKN.PL", at(2025, 2, 3, 9.2), -5_500.0),
            ("Stock purchase", "AAPL.US", at(2025, 3, 10, 15.0), -9_315.0),
            ("Deposit", "", at(2025, 6, 2, 10.0), 15_000.0),
            ("Stock purchase", "VWCE.DE", at(2025, 6, 5, 8.5), -15_480.0),
            ("Dividend", "PKN.PL", at(2025, 8, 20, 6.0), 350.0),
            ("Stock sell", "PKO.PL", at(2025, 9, 15, 13.0), 3_000.0),
        ] {
            cash.push(vec![
                t(kind),
                Cell::Empty,
                t(ticker),
                Cell::Empty,
                time,
                n(amount),
                n(1.0),
                t(""),
            ]);
        }
        let mut open = vec![
            vec![t("Account number"), t("1234567")],
            vec![t("Open Positions")],
            vec![],
            vec![t("Product"), t("Metric"), t("Amount"), t("Currency")],
        ];
        open.push(vec![t("My Trades"), t("Open position value"), n(0.0), t("PLN")]);
        open.push(vec![]);
        open.push(
            [
                "Product",
                "Instrument/Position",
                "Ticker",
                "Category",
                "Type",
                "Volume",
                "Value",
                "Current price",
                "Open price",
                "Open time (UTC)",
                "Net Profit",
            ]
            .map(t)
            .to_vec(),
        );
        for (name, ticker, category, side, volume, open_price, time, value, profit) in [
            (
                "CD Projekt",
                "CDR.PL",
                "STOCK",
                "BUY",
                20.0,
                230.0,
                at(2025, 1, 15, 9.5),
                4_600.0,
                0.0,
            ),
            (
                "Orlen",
                "PKN.PL",
                "STOCK",
                "BUY",
                100.0,
                55.0,
                at(2025, 2, 3, 9.2),
                5_500.0,
                0.0,
            ),
            (
                "Apple",
                "AAPL.US",
                "STOCK",
                "BUY",
                10.0,
                230.0,
                at(2025, 3, 10, 15.0),
                9_315.0,
                0.0,
            ),
            (
                "Vanguard FTSE All-World",
                "VWCE.DE",
                "ETF",
                "BUY",
                30.0,
                120.0,
                at(2025, 6, 5, 8.5),
                15_480.0,
                0.0,
            ),
            (
                "US500",
                "US500",
                "CFD",
                "SELL",
                0.1,
                6_000.0,
                at(2026, 11, 20, 10.0),
                0.0,
                120.0,
            ),
        ] {
            open.push(vec![t("My Trades"), t(name), t(ticker), t(category)]);
            open.push(vec![
                t("My Trades"),
                n(1.0),
                Cell::Empty,
                Cell::Empty,
                t(side),
                n(volume),
                n(value),
                Cell::Empty,
                n(open_price),
                time,
                n(profit),
            ]);
        }
        let book = workbook(&[
            ("Closed Positions", closed),
            ("Cash Operations", cash),
            ("Open Positions", open),
        ]);
        std::fs::write(path, book).expect("write sample export");
    }

    /// A sample export priced live and painted: `$XTB_CAPTURE/tile.png` and `chart-<range>.png`.
    /// Use a scratch APPDATA so the real config is never touched:
    /// `APPDATA=<tmp> XTB_CAPTURE=<dir> cargo test xtb_live -- --ignored --test-threads=1`.
    #[test]
    #[ignore = "network"]
    fn xtb_live_capture() {
        let Ok(dir) = std::env::var("XTB_CAPTURE") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let file = dir.join("account_1234567_pl_xlsx_2005-12-31_2026-11-27.xlsx");
        write_sample(&file);
        crate::rt::init();
        crate::config::init();
        crate::services::poller::init();
        register_widget(definition());
        let mut instance = WidgetInstance::new("xtb-live", "finance-xtb");
        instance.config = defaults();
        instance
            .config
            .insert("file".into(), Value::String(file.to_string_lossy().into_owned()));
        crate::config::update(|c| c.widgets = vec![instance.clone()]);
        let mounted = mount_widget(&instance).expect("mounted");
        let m2 = mounted.clone();
        let tile = dir.join("tile.png");
        crate::rt::set_timeout(6000, move || {
            let w = m2.state.downcast_ref::<XtbWidget>().expect("xtb state");
            for line in tip_lines(&w.state.get(), &m2.ctx.config_map()) {
                println!("tip: {line}");
            }
            super::super::live::paint(
                super::super::live::tiles(std::slice::from_ref(&m2)),
                260.0,
                ui::dock::height() as f32,
                &tile,
            );
        });
        for (i, range) in ["1d", "1y", "max"].into_iter().enumerate() {
            let m = mounted.clone();
            let start = 6500 + i as u64 * 7000;
            crate::rt::set_timeout(start, move || {
                m.ctx.set_quiet("range", Value::String(range.into()));
                let w = m.state.downcast_ref::<XtbWidget>().expect("xtb state");
                set_chart_source(xtb_source(&m.ctx, &w.state));
            });
            let path = dir.join(format!("chart-{range}.png"));
            crate::rt::set_timeout(start + 6000, move || {
                hover_fraction(0.6);
                super::super::live::paint_panel(&path);
            });
        }
        crate::rt::set_timeout(6500 + 3 * 7000 + 500, || crate::rt::quit(0));
        crate::rt::run();
    }
}
