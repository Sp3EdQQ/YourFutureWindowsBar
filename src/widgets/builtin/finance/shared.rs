//! Port of `src/widgets/builtin/finance/shared.tsx`: what the finance tiles share — the two-row
//! layout with its brand badge, the revenue and quote tiles, their settings, tips, refresh loops
//! and the chart panel sources.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::config::on_config_saved;
use crate::menu::MenuItem;
use crate::menu::chart_panel::{Applied, ChartSource, HistoryCb, Mode, PanelOption, option, toggle_chart_panel};
use crate::native::locale_format::{format_date_picture, format_day_month, format_time};
use crate::net::http::HttpError;
use crate::net::remote::{Done, Run, refresh_widget};
use crate::rt::{self, TimerId};
use crate::services::clock::now_ms;
use crate::services::finance_providers::{
    CompareTo, DAY_MS, Day, History, MoneyFormat, Period, Point, Quote, Revenue, Task, as_compare_to, as_period,
    civil_days, civil_from_days, compare_span, compare_sum, error_text, fx_rate, history_days, invalidate, local_ms,
    midnight, money, period_change, period_days, period_span, period_sum, price, price_in, span_days, today,
};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::svg::{Svg, rounded_rect};
use crate::ui::{Align, El, Justify, column, row, svg, text, view};
use crate::util::js_to_fixed;
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::{Tile, compact_view, sparkline};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

// ---------------------------------------------------------------- config access

/// `String(config[key] ?? "")`.
pub fn cfg_str(c: &Map<String, Value>, key: &str) -> String {
    match c.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// `config[key] !== false`.
pub fn cfg_on(c: &Map<String, Value>, key: &str) -> bool {
    c.get(key) != Some(&Value::Bool(false))
}

/// `String(config[key] || fallback)`.
pub fn cfg_or(c: &Map<String, Value>, key: &str, fallback: &str) -> String {
    let s = cfg_str(c, key);
    if s.is_empty() { fallback.to_string() } else { s }
}

/// The comparison a revenue tile's settings ask for: None when "Zmiana" is off.
pub fn compare_of(c: &Map<String, Value>) -> Option<CompareTo> {
    cfg_on(c, "compare").then(|| as_compare_to(&cfg_str(c, "compareTo")))
}

// ---------------------------------------------------------------- layout

/// Below 34 px (a 40–44 px bar) two rows do not fit the tile: the tiles put the change beside the
/// value on one row and leave the chart out (the tip still explains every number).
pub fn one_row() -> bool {
    ui::tile::height() < 34.0
}

/// Title row of a two-row tile: the badge's height, so both rows fit inside the tile's border.
pub const TITLE_ROW: f32 = 14.0;

/// Height left for the chart row: the tile minus its 1 px border on each side, the title row, the
/// 2 px gap and 1 px of air above and below.
pub fn chart_row() -> f32 {
    (ui::tile::height() as f32 - 2.0 - TITLE_ROW - 2.0 - 2.0)
        .floor()
        .clamp(10.0, 22.0)
}

/// A two-row tile's brand mark: on the left, centred on both rows (like an app icon beside its two
/// lines). One-row tiles keep it inline.
pub const BIG_BADGE: f32 = 22.0;

/// Round brand mark with a letter.
pub fn badge(color: &str, letter: &str, size: Option<f32>) -> El {
    let size = size.unwrap_or(14.0);
    view()
        .s(|s| {
            s.w(size)
                .h(size)
                .radius(size / 2.0)
                .bg(color)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
        })
        .child(text(letter.to_string()).s(|s| {
            s.font_size((size * 0.62).round())
                .weight(800)
                .fg("#fff")
                .line_height(1.0)
        }))
}

/// Two rows: the badge centred on the left and the rows beside it. One row: just the rows.
pub fn badge_rows(color: &str, letter: &str, children: Vec<El>) -> El {
    let rows = column()
        .s(|s| s.flex(1).gap(2).justify(Justify::Center).min_w(0))
        .children(children);
    if one_row() {
        return rows;
    }
    row()
        .s(|s| s.flex(1).gap(8).align(Align::Center).min_w(0))
        .child(badge(color, letter, Some(BIG_BADGE)))
        .child(rows)
}

/// "demo" or the short error after a title.
pub fn status(demo: bool, error: &str) -> Option<El> {
    if !error.is_empty() {
        return Some(text(error.to_string()).s(|s| s.font_size(10).fg(ui::DANGER).shrink(0)));
    }
    demo.then(|| text("demo").s(|s| s.font_size(10).fg(ui::FAINT).shrink(0)))
}

/// The tile's title with its "demo" / error tag after it, on one baseline; it gives way (clips)
/// before the value on its right.
pub fn tile_title(title: &str, demo: bool, error: &str) -> El {
    row()
        .s(|s| s.flex(1).align(Align::Center).gap(4).clip())
        .child(text(title.to_string()).s(|s| {
            s.font_size(11)
                .weight(600)
                .fg(ui::TEXT)
                .shrink(1)
                .min_w(0)
                .clip()
                .ellipsis()
        }))
        .child(status(demo, error))
}

// ---------------------------------------------------------------- shared options

fn currency_name(code: &str) -> &str {
    match code {
        "BRL" => "Real brazylijski",
        "USD" => "Dolar amerykański",
        "EUR" => "Euro",
        "GBP" => "Funt szterling",
        "JPY" => "Jen japoński",
        "CAD" => "Dolar kanadyjski",
        "AUD" => "Dolar australijski",
        "CHF" => "Frank szwajcarski",
        "MXN" => "Peso meksykańskie",
        "ARS" => "Peso argentyńskie",
        "CNY" => "Juan chiński",
        "INR" => "Rupia indyjska",
        "KRW" => "Won południowokoreański",
        "TRY" => "Lira turecka",
        "ZAR" => "Rand południowoafrykański",
        "SEK" => "Korona szwedzka",
        "NOK" => "Korona norweska",
        "DKK" => "Korona duńska",
        "PLN" => "Złoty",
        "NZD" => "Dolar nowozelandzki",
        "SGD" => "Dolar singapurski",
        "HKD" => "Dolar hongkoński",
        other => other,
    }
}

/// Display currencies for revenue and quotes (all on open.er-api).
pub const DISPLAY_CURRENCIES: [&str; 10] = ["BRL", "USD", "EUR", "GBP", "JPY", "CAD", "AUD", "CHF", "MXN", "ARS"];

/// "USD · Dolar amerykański" choices.
pub fn currency_options(codes: &[&str]) -> Vec<(String, String)> {
    codes
        .iter()
        .map(|c| (c.to_string(), format!("{c} · {}", currency_name(c))))
        .collect()
}

/// "Waluta konta" plus the display currencies.
pub fn display_currency_options(original: &str) -> Vec<(String, String)> {
    let mut out = vec![("original".to_string(), original.to_string())];
    out.extend(currency_options(&DISPLAY_CURRENCIES));
    out
}

/// A choice setting from owned options.
pub fn choice_of(key: &'static str, label: &str, options: Vec<(String, String)>) -> Setting {
    let mut s = Setting::choice(key, label, &[]);
    s.kind = crate::widgets::SettingKind::Choice(options);
    s
}

/// "Odświeżaj co" (minutes as strings).
pub fn refresh_setting() -> Setting {
    Setting::choice(
        "refresh",
        "Odświeżaj co",
        &[("5", "5 min"), ("15", "15 min"), ("30", "30 min"), ("60", "1 godz.")],
    )
}

/// The display options every revenue tile shares (provider tiles and the total), on top of `own`.
pub fn revenue_defaults(chart: &str, own: Value) -> Map<String, Value> {
    let mut c = json!({
        "currency": "original",
        "period": "30d",
        "chart": chart,
        "compare": true,
        "compareTo": "previous",
        "click": "panel",
        "format": "compact",
        "value": "net",
        "refresh": "15",
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    if let Value::Object(own) = own {
        c.extend(own);
    }
    c
}

fn period_setting() -> Setting {
    Setting::choice(
        "period",
        "Okres",
        &[
            ("7d", "7 dni"),
            ("30d", "30 dni"),
            ("month", "Bieżący miesiąc"),
            ("prevmonth", "Poprzedni miesiąc"),
            ("90d", "90 dni"),
            ("365d", "12 miesięcy"),
        ],
    )
}

/// "Po kliknięciu": the chart panel (default) or the source's site.
pub fn click_setting() -> Setting {
    Setting::choice(
        "click",
        "Po kliknięciu",
        &[("panel", "Otwórz panel"), ("site", "Otwórz witrynę źródła")],
    )
}

/// The tile's node id (its hover tip's id): the panel sits above it.
pub fn tile_anchor(ctx: &Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

/// A chart tile's left click: the chart panel, or the source's site when "Po kliknięciu" says so.
pub fn chart_click(
    click: &str,
    url: Option<String>,
    source: impl Fn() -> ChartSource + 'static,
) -> impl Fn() + 'static {
    let site = click == "site";
    move || match (&url, site) {
        (Some(u), true) => launch(u),
        _ => toggle_chart_panel(source()),
    }
}

/// "Otwórz wykres" and "Otwórz witrynę źródła", for the right-click menu.
pub fn chart_menu(source: impl Fn() -> ChartSource + 'static, url: Option<String>) -> Vec<MenuItem> {
    // AreaChart.
    let mut items = vec![MenuItem::new("Otwórz wykres", move || toggle_chart_panel(source())).icon("\u{E9D2}")];
    if let Some(u) = url {
        items.push(MenuItem::new("Otwórz witrynę źródła", move || launch(&u)).icon("star"));
    }
    items
}

/// The revenue display settings; `original` offers "Waluta konta", `gross` the Netto/Brutto choice.
pub fn revenue_settings(original: bool, gross: bool, site: bool) -> Vec<Setting> {
    let currency = if original {
        choice_of(
            "currency",
            "Waluta wyświetlania",
            display_currency_options("Waluta konta"),
        )
        .describe("Przelicza po dzisiejszym kursie; bez kursu pokazuje walutę konta.")
    } else {
        choice_of("currency", "Waluta wyświetlania", currency_options(&DISPLAY_CURRENCIES))
            .describe("Dostawcy są przeliczani po dzisiejszym kursie; cel jest w tej walucie.")
    };
    let mut out = vec![
        currency,
        period_setting(),
        Setting::choice(
            "chart",
            "Wykres",
            &[("bars", "Słupki"), ("line", "Linia"), ("none", "Brak")],
        ),
        Setting::toggle("compare", "Zmiana").describe("Porównuje sumę z innym okresem."),
        Setting::choice(
            "compareTo",
            "Porównaj z",
            &[("previous", "Poprzedni okres"), ("year", "Ten sam okres rok wcześniej")],
        )
        .when(|c| cfg_on(c, "compare")),
        Setting::choice(
            "format",
            "Format",
            &[("compact", "Skrócony (12,3 tys. zł)"), ("full", "Pełny (z groszami)")],
        ),
    ];
    if site {
        out.push(click_setting());
    }
    if gross {
        out.push(Setting::choice(
            "value",
            "Kwota",
            &[("net", "Netto"), ("gross", "Brutto")],
        ));
    }
    out.push(refresh_setting());
    out
}

/// Loads now, again every config.refresh minutes (default `minutes`), and about a second after any
/// setting changes (debounced so typing a key does not fire a request per keystroke). The period is
/// net::remote's refresh loop: it rests while the dock is covered, backs off after a failed load
/// (`failed`) and, while every quote shown is of a closed market (`closed`), waits an hour.
pub fn poll(
    ctx: &Ctx,
    load: Rc<dyn Fn(Done)>,
    minutes: f64,
    failed: Option<Rc<dyn Fn() -> bool>>,
    closed: Option<Rc<dyn Fn() -> bool>>,
) {
    let signature = {
        let ctx = ctx.clone();
        move || Value::Object(ctx.config_map()).to_string()
    };
    let applied = Rc::new(RefCell::new(signature()));
    let every: Rc<dyn Fn() -> u64> = {
        let ctx = ctx.clone();
        Rc::new(move || {
            let m = ctx.get_f64("refresh", 0.0);
            let m = if m.is_nan() || m == 0.0 { minutes } else { m };
            let ms = m * 60_000.0;
            let ms = if closed.as_ref().is_some_and(|f| f()) {
                ms.max(60.0 * 60_000.0)
            } else {
                ms
            };
            ms.max(0.0) as u64
        })
    };
    let run: Run = Rc::new(move |done| load(done));
    let lp = refresh_widget(ctx, every, run, failed);
    // Settings are saved as they are typed: reload once they rest for a second.
    let settle: Rc<Cell<Option<TimerId>>> = Rc::new(Cell::new(None));
    let s2 = settle.clone();
    let off = on_config_saved(move || {
        rt::clear_slot(&s2);
        let (signature, applied, lp) = (signature.clone(), applied.clone(), lp.clone());
        let id = rt::set_timeout(1000, move || {
            let sig = signature();
            if *applied.borrow() == sig {
                return;
            }
            *applied.borrow_mut() = sig;
            lp.now();
        });
        s2.set(Some(id));
    });
    ctx.on_dispose(move || {
        off();
        rt::clear_slot(&settle);
    });
}

/// Deterministic, gently rising demo days for the gallery and keyless tiles (186 days, today last).
pub fn demo_daily(base: f64, seed: f64, days: usize) -> Vec<f64> {
    (0..days)
        .map(|i| {
            let i = i as f64;
            crate::util::js_round(base * (0.75 + i / days as f64 / 2.0 + 0.25 * (i * 1.7 + seed).sin().powi(2)))
        })
        .collect()
}

/// "Odśwież teraz".
pub fn refresh_item(refresh: Rc<dyn Fn()>) -> MenuItem {
    MenuItem::new("Odśwież teraz", move || refresh()).icon("download")
}

/// The period's days for the chart; long periods are summed into at most 31 columns.
pub fn chart_values(daily: &[f64], period: Period, t: Day) -> Vec<f64> {
    let days = period_days(daily, period, t);
    let k = days.len().div_ceil(31);
    if k <= 1 {
        return days.to_vec();
    }
    let mut out = Vec::new();
    let mut end = days.len();
    while end > 0 {
        let start = end.saturating_sub(k);
        out.insert(0, days[start..end].iter().sum());
        end = start;
    }
    out
}

/// Daily columns scaled into width × height; today is drawn brighter. `relative` scales from the
/// lowest value instead of zero (prices: a 2 % move would otherwise be invisible).
pub fn bars(values: &[f64], width: f32, height: f32, color: &str, relative: bool) -> El {
    // At most one 1 px column + 1 px gap per 2 px: longer series keep each bucket's last value (prices) or its sum.
    let cap = (((width + 1.0) / 2.0).floor() as usize).max(1);
    let mut values = values.to_vec();
    if values.len() > cap {
        let k = values.len().div_ceil(cap);
        let mut out = Vec::new();
        let mut end = values.len();
        while end > 0 {
            let start = end.saturating_sub(k);
            let chunk = &values[start..end];
            out.insert(
                0,
                if relative {
                    chunk[chunk.len() - 1]
                } else {
                    chunk.iter().sum()
                },
            );
            end = start;
        }
        values = out;
    }
    let n = values.len();
    if n == 0 {
        return view().s(|s| s.w(width).h(height));
    }
    let max = values.iter().copied().fold(0.0f64, f64::max);
    let max = if max == 0.0 { 1.0 } else { max };
    let lowest = values.iter().copied().fold(f64::INFINITY, f64::min);
    let floor = if relative { lowest - (max - lowest) * 0.15 } else { 0.0 };
    let span = if max - floor == 0.0 { 1.0 } else { max - floor };
    let gap = if n > 20 { 1.0 } else { 2.0 };
    let w = ((width - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
    let mut shape = Svg::with_box([0.0, 0.0, width, height]);
    for (i, v) in values.iter().enumerate() {
        let h = (((v - floor).max(0.0) / span) as f32 * height).max(1.5);
        shape = shape.shape(
            rounded_rect(i as f32 * (w + gap), height - h, w, h, (w / 2.0).min(1.5))
                .fill(color)
                .fill_opacity(if i == n - 1 { 1.0 } else { 0.55 })
                .stroke("none"),
        );
    }
    svg(shape, width, height)
}

/// "Wykres": Linia | Słupki | Brak.
pub fn chart_setting() -> Setting {
    Setting::choice(
        "chart",
        "Wykres",
        &[("line", "Linia"), ("bars", "Słupki"), ("none", "Brak")],
    )
}

pub fn as_chart(value: &str, fallback: &'static str) -> &'static str {
    match value {
        "line" => "line",
        "bars" => "bars",
        "none" => "none",
        _ => fallback,
    }
}

/// "dziś", "wczoraj" or "pon., 12.05".
pub fn day_label(ms: f64) -> String {
    let diff = crate::util::js_round((midnight(now_ms()) - midnight(ms)) / DAY_MS) as i64;
    match diff {
        0 => "dziś".into(),
        1 => "wczoraj".into(),
        _ => format!("{}, {}", format_date_picture(ms, "ddd"), format_day_month(ms)),
    }
}

/// "dziś o 14:05", "wczoraj o 21:00", "pon., 12.05 o 09:30".
pub fn moment_label(ms: f64) -> String {
    format!("{} o {}", day_label(ms), format_time(ms, false, false))
}

/// "▲ 1,34%" / "▼ 0,25%", as the tile shows it.
pub fn change_text(value: f64, digits: usize) -> String {
    format!(
        "{} {}%",
        if value >= 0.0 { "▲" } else { "▼" },
        js_to_fixed(value.abs(), digits).replace('.', ",")
    )
}

/// "▲ 1,34%" flush right in the room left (`inline`: just its own width, beside the value on one row).
pub fn delta(value: f64, digits: Option<usize>, inline: bool) -> El {
    let up = value >= 0.0;
    let v = value.abs();
    let number = match digits {
        Some(d) if d > 0 => js_to_fixed(v, d).replace('.', ","),
        _ => crate::util::js_round(v).to_string(),
    };
    view()
        .s(|s| {
            let s = s.align(Align::End).shrink(0);
            if inline { s } else { s.flex(1) }
        })
        .child(text(format!("{} {number}%", if up { "▲" } else { "▼" })).s(|s| {
            s.font_size(10)
                .weight(700)
                .fg(if up { ui::GREEN } else { ui::DANGER })
                .tabular()
        }))
}

/// The chart of the period (bars, line or none) with the change vs the previous period, or the period name.
pub fn trend(daily: &[f64], c: &Map<String, Value>, chart: &str, width: Option<f32>) -> El {
    let t = today();
    let period = as_period(&cfg_str(c, "period"));
    let values = chart_values(daily, period, t);
    let change = compare_of(c).and_then(|to| period_change(daily, period, to, t));
    let width = width.unwrap_or(128.0);
    let h = chart_row();
    let label = view()
        .s(|s| s.flex(1).align(if chart == "none" { Align::Start } else { Align::End }))
        .child(text(period.label()).s(|s| s.font_size(10).fg(ui::MUTED)));
    let graph = match chart {
        "none" => None,
        "line" => Some(sparkline(&values, width, h, ui::GREEN)),
        _ => Some(bars(&values, width, h - 2.0, ui::GREEN, false)),
    };
    let none = graph.is_none();
    let mut out = row().s(|s| s.align(Align::Center).gap(6).h(h));
    out = match graph {
        Some(g) => out.child(g),
        None => out.child(label.clone()),
    };
    match change {
        Some(d) => out.child(delta(d, None, false)),
        None if none => out,
        None => out.child(label),
    }
}

/// Revenue in the display currency; on a failed rate it stays in the account currency.
pub fn displayed(r: Revenue, target: &str, gross: bool, done: impl FnOnce(Vec<f64>, String) + 'static) {
    let values = match (gross, r.gross) {
        (true, Some(g)) => g,
        _ => r.daily,
    };
    if target.is_empty() || target == "original" || target.eq_ignore_ascii_case(&r.currency) {
        return done(values, r.currency);
    }
    let target = target.to_string();
    let currency = r.currency.clone();
    fx_rate(&r.currency, &target.clone(), move |rate| match rate {
        Ok(rate) => done(values.iter().map(|v| v * rate).collect(), target),
        Err(_) => done(values, currency),
    });
}

// ---------------------------------------------------------------- revenue providers

#[derive(Clone, Debug, PartialEq)]
pub struct RevenueState {
    pub daily: Vec<f64>,
    pub currency: String,
    pub demo: bool,
    pub error: String,
}

/// A provider tile's state and its "Odśwież teraz".
pub struct RevenueWidget {
    pub state: Store<RevenueState>,
    pub refresh: Rc<dyn Fn()>,
}

/// A revenue provider: what its tile is called, where its data comes from, how to load it.
pub struct RevenueSpec {
    pub kind: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Badge colour and letter.
    pub brand: (&'static str, &'static str),
    /// The provider's own mark for the minimal tile of a side-edge dock (brand_icons).
    pub logo: Option<&'static str>,
    pub dashboard: &'static str,
    /// Where the numbers come from, for the tip ("API Stripe").
    pub source: Option<&'static str>,
    /// The whole default config (revenue_defaults with the provider's own keys).
    pub defaults: fn() -> Map<String, Value>,
    /// The provider's own settings (title, keys…); the display settings are appended.
    pub settings: fn() -> Vec<Setting>,
    /// Cache prefix dropped by "Odśwież teraz".
    pub cache_key: &'static str,
    /// `days` of history ending today; None when the widget has no credentials yet (demo data).
    pub load: fn(&Map<String, Value>, usize) -> Option<Task<Revenue>>,
    /// Default chart.
    pub chart: &'static str,
    /// The provider returns gross as well as net: offers "Kwota".
    pub gross: bool,
}

impl RevenueSpec {
    fn source_text(&self) -> String {
        match self.source {
            Some(s) => s.to_string(),
            None => format!("API {}", self.name.split(" (").next().unwrap_or(self.name)),
        }
    }
}

/// A provider tile: revenue of the chosen period, its chart and the change vs the period before.
pub fn revenue_widget(spec: &'static RevenueSpec) -> Definition {
    let mut settings = (spec.settings)();
    settings.extend(revenue_settings(true, spec.gross, true));
    define(
        Meta {
            kind: spec.kind,
            name: spec.name,
            description: spec.description,
            category: Category::Finance,
        },
        move |ctx| revenue_setup(spec, ctx),
        move |w: &RevenueWidget, ctx, preview| revenue_view(spec, w, ctx, preview),
    )
    .config(spec.defaults)
    .settings(settings)
    .menu(move |w: &RevenueWidget, ctx| {
        let mut first = vec![refresh_item(w.refresh.clone())];
        let ctx = ctx.clone();
        first.extend(chart_menu(
            move || provider_source(spec, &ctx),
            Some(spec.dashboard.to_string()),
        ));
        vec![first]
    })
}

fn revenue_setup(spec: &'static RevenueSpec, ctx: &Ctx) -> RevenueWidget {
    let state = Store::new(RevenueState {
        daily: demo_daily(90.0, 1.0, 186),
        currency: "usd".into(),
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
            let days = history_days(as_period(&cfg_str(&c, "period")), compare_of(&c), today());
            let pending = (spec.load)(&c, days);
            let demo = pending.is_none();
            let target = cfg_str(&c, "currency");
            let gross = cfg_str(&c, "value") == "gross";
            let (state, seq) = (state.clone(), seq.clone());
            let after = move |r: Result<Revenue, HttpError>| match r {
                Ok(r) => displayed(r, &target, gross, move |daily, currency| {
                    if id == seq.get() {
                        state.update(|s| {
                            s.daily = daily;
                            s.currency = currency;
                            s.demo = demo;
                            s.error.clear();
                        });
                    }
                    done(Ok(()));
                }),
                Err(e) => {
                    if id == seq.get() {
                        state.update(|s| s.error = error_text(&e).into());
                    }
                    done(Ok(()));
                }
            };
            match pending {
                Some(task) => task(Box::new(after)),
                None => after(Ok(Revenue {
                    daily: demo_daily(90.0, 1.0, 186),
                    gross: None,
                    currency: "usd".into(),
                })),
            }
        })
    };
    let refresh: Rc<dyn Fn()> = {
        let load = load.clone();
        Rc::new(move || {
            invalidate(spec.cache_key);
            load(Box::new(|_| {}));
        })
    };
    let failed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || !state.get().error.is_empty())
    };
    poll(ctx, load, 15.0, Some(failed), None);
    #[cfg(debug_assertions)]
    if !ctx.is_preview() {
        let ctx = ctx.clone();
        crate::menu::chart_panel::capture_on_start(move || provider_source(spec, &ctx));
    }
    RevenueWidget { state, refresh }
}

fn revenue_view(spec: &'static RevenueSpec, w: &RevenueWidget, ctx: &Ctx, preview: bool) -> El {
    let c = ctx.config_map();
    let st = w.state.get().clone();
    let label = cfg_or(&c, "label", spec.name);
    let t = today();
    let period = as_period(&cfg_str(&c, "period"));
    let total = period_sum(&st.daily, period, t);
    let tip = {
        let (state, ctx, label) = (w.state.clone(), ctx.clone(), label.clone());
        move || {
            let s = state.get().clone();
            let c = ctx.config_map();
            revenue_tip(&RevenueTip {
                label: &label,
                daily: &s.daily,
                currency: &s.currency,
                config: &c,
                source: &spec.source_text(),
                gross: spec.gross,
                demo: s.demo,
                error: &s.error,
                click: Some(if cfg_str(&c, "click") == "site" {
                    "Kliknij, aby otworzyć witrynę dostawcy"
                } else {
                    "Kliknij, aby otworzyć wykres"
                }),
            })
        }
    };
    let click = {
        let ctx = ctx.clone();
        chart_click(&cfg_str(&c, "click"), Some(spec.dashboard.to_string()), move || {
            provider_source(spec, &ctx)
        })
    };
    let (color, letter) = spec.brand;
    // Compact (side-edge column): the brand's mark over the period's total.
    if compact_view(preview) {
        let icon = match spec.logo {
            Some(logo) => brand_icon(logo, None),
            None => badge(color, letter, Some(ui::app::icon() as f32)),
        };
        let mut tile = Tile::new()
            .icon(icon)
            .value(money(total, &st.currency, MoneyFormat::Compact), None)
            .tip(&tile_anchor(ctx), tip)
            .preview(preview)
            .child(badge(color, letter, Some(BIG_BADGE)))
            .child(
                text(money(total, &st.currency, MoneyFormat::Compact))
                    .s(|s| s.font_size(11).weight(700).fg(ui::TEXT).tabular()),
            );
        if !preview {
            tile = tile.on_click(click);
        }
        return tile.build();
    }
    let one = one_row();
    let format = if cfg_str(&c, "format") == "full" {
        MoneyFormat::Full
    } else {
        MoneyFormat::Compact
    };
    let mut title = row().s(|s| s.align(Align::Center).gap(6).h(TITLE_ROW));
    if one {
        title = title.child(badge(color, letter, None));
    }
    title = title.child(tile_title(&label, st.demo, &st.error));
    if one && let Some(d) = compare_of(&c).and_then(|to| period_change(&st.daily, period, to, t)) {
        title = title.child(delta(d, None, true));
    }
    title =
        title.child(text(money(total, &st.currency, format)).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular()));
    let mut rows = vec![title];
    if !one {
        let chart = cfg_or(&c, "chart", spec.chart);
        rows.push(trend(&st.daily, &c, &chart, Some(112.0)));
    }
    let mut tile = Tile::new()
        .width(if one { 196 } else { 210 })
        .tip(&tile_anchor(ctx), tip)
        .preview(preview)
        .child(badge_rows(color, letter, rows));
    if !one {
        tile = tile.lead_round();
    }
    if !preview {
        tile = tile.on_click(click);
    }
    tile.build()
}

// ---------------------------------------------------------------- the chart panel of revenue tiles

pub fn revenue_ranges() -> Vec<PanelOption> {
    vec![
        option("7d", "7D"),
        option("30d", "30D"),
        option("month", "Ten mies."),
        option("prevmonth", "Poprz. mies."),
        option("90d", "90D"),
        option("365d", "Rok"),
    ]
}

pub fn revenue_compares() -> Vec<PanelOption> {
    vec![
        option("none", "Brak"),
        option("previous", "Poprzedni okres"),
        option("year", "Poprzedni rok"),
    ]
}

/// The local midnight `days_ago` days before today.
fn day_at(days_ago: i64) -> f64 {
    let t = today();
    local_ms(civil_from_days(civil_days(t.y, t.m0, t.d) - days_ago), 0)
}

/// The days of a span as dated points (the span's own dates).
fn span_points(daily: &[f64], span: (i64, i64)) -> Vec<Point> {
    let days = span_days(daily, span);
    let first = span.1 + days.len() as i64 - 1;
    days.iter()
        .enumerate()
        .map(|(i, v)| Point {
            at: day_at(first - i as i64),
            v: *v,
        })
        .collect()
}

/// Days of revenue in the display currency, for the chart panel.
#[derive(Clone, Debug)]
pub struct Daily {
    pub daily: Vec<f64>,
    pub currency: String,
    pub demo: bool,
}

pub type DailyCb = Box<dyn FnOnce(Result<Daily, HttpError>)>;

/// A revenue tile's chart panel: daily amounts over the range, accumulated, and the span it is compared with.
pub struct RevenueSource {
    pub ctx: Ctx,
    pub title: String,
    pub brand: (String, String),
    pub source: String,
    pub url: Option<String>,
    pub load_daily: Rc<dyn Fn(usize, DailyCb)>,
}

pub fn revenue_source(o: RevenueSource) -> ChartSource {
    let c = o.ctx.config_map();
    let format = if cfg_str(&c, "format") == "full" {
        MoneyFormat::Full
    } else {
        MoneyFormat::Compact
    };
    let current = |c: &Map<String, Value>| match compare_of(c) {
        None => "none".to_string(),
        Some(to) => to.key().to_string(),
    };
    let load_daily = o.load_daily.clone();
    let load = move |range: &str, cb: HistoryCb| {
        let t = today();
        let period = as_period(range);
        load_daily(
            history_days(period, None, t),
            Box::new(move |r| {
                cb(r.map(|r| History {
                    points: span_points(&r.daily, period_span(period, t)),
                    currency: r.currency,
                    name: None,
                    as_of: now_ms(),
                    demo: r.demo,
                }))
            }),
        );
    };
    let load_daily = o.load_daily.clone();
    let load_compare = move |range: &str, compare: &str, cb: crate::menu::chart_panel::CompareCb| {
        let t = today();
        let period = as_period(range);
        let to = as_compare_to(compare);
        load_daily(
            history_days(period, Some(to), t),
            Box::new(move |r| {
                cb(r.map(|r| {
                    let span = compare_span(period, to, t);
                    (span.0 < r.daily.len() as i64).then(|| History {
                        points: span_points(&r.daily, span),
                        currency: r.currency,
                        name: None,
                        as_of: day_at(span.1) + DAY_MS - 1.0,
                        demo: false,
                    })
                }))
            }),
        );
    };
    let (apply_ctx, applied_ctx) = (o.ctx.clone(), o.ctx.clone());
    ChartSource {
        key: o.ctx.instance_id().to_string(),
        anchor: tile_anchor(&o.ctx),
        title: o.title,
        brand: o.brand,
        mode: Mode::Sum,
        ranges: revenue_ranges(),
        range: as_period(&cfg_str(&c, "period")).key().to_string(),
        compares: revenue_compares(),
        compare: current(&c),
        symbol_input: None,
        intraday: None,
        load: Rc::new(load),
        load_compare: Some(Rc::new(load_compare)),
        format: Rc::new(move |v, currency| money(v, currency, format)),
        source: o.source,
        url: o.url,
        apply: Some(Rc::new(move |range: &str, compare: &str| {
            apply_ctx.set_quiet("period", Value::String(range.to_string()));
            apply_ctx.set_quiet("compare", Value::Bool(compare != "none"));
            if compare != "none" {
                apply_ctx.set_quiet("compareTo", Value::String(compare.to_string()));
            }
            apply_ctx.save();
        })),
        applied: Some(Rc::new(move || {
            let c = applied_ctx.config_map();
            Applied {
                range: as_period(&cfg_str(&c, "period")).key().to_string(),
                compare: Some(current(&c)),
            }
        })),
        flows: None,
    }
}

/// A provider's days in the display currency, or demo days without credentials.
fn revenue_daily(spec: &'static RevenueSpec, c: &Map<String, Value>, days: usize, done: DailyCb) {
    let pending = (spec.load)(c, days);
    let demo = pending.is_none();
    let target = cfg_str(c, "currency");
    let gross = cfg_str(c, "value") == "gross";
    let after = move |r: Result<Revenue, HttpError>| match r {
        Ok(r) => displayed(r, &target, gross, move |daily, currency| {
            done(Ok(Daily { daily, currency, demo }))
        }),
        Err(e) => done(Err(e)),
    };
    match pending {
        Some(task) => task(Box::new(after)),
        None => after(Ok(Revenue {
            daily: demo_daily(90.0, 1.0, days),
            gross: None,
            currency: "usd".into(),
        })),
    }
}

fn provider_source(spec: &'static RevenueSpec, ctx: &Ctx) -> ChartSource {
    let c = ctx.config_map();
    let daily_ctx = ctx.clone();
    revenue_source(RevenueSource {
        ctx: ctx.clone(),
        title: cfg_or(&c, "label", spec.name),
        brand: (spec.brand.0.to_string(), spec.brand.1.to_string()),
        source: spec.source_text(),
        url: Some(spec.dashboard.to_string()),
        load_daily: Rc::new(move |days, cb| revenue_daily(spec, &daily_ctx.config_map(), days, cb)),
    })
}

// ---------------------------------------------------------------- markets

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuoteState {
    pub quote: Quote,
    pub demo: bool,
    pub error: String,
}

/// A quote tile's state and its "Odśwież teraz".
pub struct QuoteWidget {
    pub state: Store<QuoteState>,
    pub refresh: Rc<dyn Fn()>,
}

/// What a price tile shows: symbol, price, change and a line.
pub struct QuoteTile {
    pub title: String,
    pub state: QuoteState,
    pub color: String,
    pub letter: String,
    pub prefix: Option<String>,
    /// Shows the price with its currency (used when it was converted to a display currency).
    pub currency: Option<String>,
    pub digits: Option<usize>,
    pub chart: &'static str,
    /// False hides the change ("Zmiana: Brak").
    pub delta: bool,
    /// What the change compares, shown where the chart would be when there is no chart.
    pub caption: Option<String>,
    /// What the hover tip says: source, period and what the change compares.
    pub tip: Option<Rc<dyn Fn() -> Vec<String>>>,
    pub tip_id: Option<String>,
    pub preview: bool,
    pub on_click: Option<Rc<dyn Fn()>>,
}

impl QuoteTile {
    pub fn build(self) -> El {
        let st = &self.state;
        let q = &st.quote;
        let up = q.change >= 0.0;
        let color = if !self.delta {
            ui::BLUE
        } else if up {
            ui::GREEN
        } else {
            ui::DANGER
        };
        let one = one_row();
        let second = !one && (self.chart != "none" || self.delta);
        let value = match &self.currency {
            Some(cur) => price_in(q.price, cur, self.digits),
            None => format!(
                "{}{}",
                self.prefix.as_deref().unwrap_or(""),
                price(q.price, self.digits)
            ),
        };
        let with_common = |mut tile: Tile| {
            if let (Some(tip), Some(id)) = (self.tip.clone(), self.tip_id.as_ref()) {
                tile = tile.tip(id, move || tip());
            }
            if let Some(f) = self.on_click.clone() {
                tile = tile.on_click(move || f());
            }
            tile.preview(self.preview)
        };
        // Compact (side-edge column): the badge, the price and the change under it.
        if compact_view(self.preview) {
            let mut tile = Tile::new()
                .icon(badge(&self.color, &self.letter, Some(ui::app::icon() as f32)))
                .value(value.clone(), self.delta.then_some(color))
                .child(badge(&self.color, &self.letter, Some(BIG_BADGE)))
                .child(text(value).s(|s| s.font_size(11).weight(700).fg(ui::TEXT).tabular()));
            if self.delta {
                tile = tile.child(
                    text(format!(
                        "{} {}%",
                        if up { "▲" } else { "▼" },
                        js_to_fixed(q.change.abs(), 1).replace('.', ",")
                    ))
                    .s(|s| s.font_size(9).weight(700).fg(color).tabular()),
                );
            }
            return with_common(tile).build();
        }
        let mut title = row().s(|s| s.align(Align::Center).gap(6).h(TITLE_ROW));
        if one {
            title = title.child(badge(&self.color, &self.letter, None));
        }
        title = title.child(tile_title(&self.title, st.demo, &st.error));
        if one && self.delta {
            title = title.child(delta(q.change, Some(1), true));
        }
        title = title.child(text(value).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular()));
        let mut rows = vec![title];
        if second {
            let w = if self.delta { 86.0 } else { 140.0 };
            let h = chart_row();
            let graph = match self.chart {
                "line" => sparkline(&q.series, w, h, color),
                "bars" => bars(&q.series, w, h - 2.0, color, true),
                _ => text(self.caption.clone().unwrap_or_default()).s(|s| s.font_size(10).fg(ui::MUTED)),
            };
            let mut r = row().s(|s| s.align(Align::Center).gap(6).h(h)).child(graph);
            if self.delta {
                r = r.child(delta(q.change, Some(2), false));
            }
            rows.push(r);
        }
        let mut tile =
            Tile::new()
                .width(if one { 176 } else { 190 })
                .child(badge_rows(&self.color, &self.letter, rows));
        if !one {
            tile = tile.lead_round();
        }
        with_common(tile).build()
    }
}

pub type QuoteFetch = Rc<dyn Fn(&Map<String, Value>, Box<dyn FnOnce(Result<Quote, HttpError>)>)>;

/// Polls `fetch` (every config.refresh minutes, and on setting changes) into a QuoteState that starts as demo.
pub fn quote_setup(
    ctx: &Ctx,
    demo: Quote,
    fetch: QuoteFetch,
    cache_key: fn(&Map<String, Value>) -> String,
    minutes: f64,
) -> QuoteWidget {
    let state = Store::new(QuoteState {
        quote: demo,
        demo: true,
        error: String::new(),
    });
    let seq = Rc::new(Cell::new(0u64));
    let load: Rc<dyn Fn(Done)> = {
        let (state, ctx, seq) = (state.clone(), ctx.clone(), seq.clone());
        Rc::new(move |done: Done| {
            seq.set(seq.get() + 1);
            let id = seq.get();
            let (state, seq) = (state.clone(), seq.clone());
            fetch(
                &ctx.config_map(),
                Box::new(move |r| {
                    if id == seq.get() {
                        match r {
                            Ok(q) => state.update(|s| {
                                s.quote = q;
                                s.demo = false;
                                s.error.clear();
                            }),
                            Err(e) => state.update(|s| s.error = error_text(&e).into()),
                        }
                    }
                    done(Ok(()));
                }),
            );
        })
    };
    let refresh: Rc<dyn Fn()> = {
        let (load, ctx) = (load.clone(), ctx.clone());
        Rc::new(move || {
            invalidate(&cache_key(&ctx.config_map()));
            load(Box::new(|_| {}));
        })
    };
    let failed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || !state.get().error.is_empty())
    };
    let closed: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || {
            let s = state.get();
            !s.demo && s.quote.closed
        })
    };
    poll(ctx, load, minutes, Some(failed), Some(closed));
    QuoteWidget { state, refresh }
}

/// A smooth demo intraday line ending at `last`.
pub fn demo_series(last: f64, n: usize, seed: f64) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let i = i as f64;
            last * (1.0 - 0.012 + 0.012 * (i / (n as f64 - 1.0)) + 0.004 * (i * 0.6 + seed).sin())
        })
        .collect()
}

/// What the total is "in" (locative) and what it is compared with (genitive), per period.
fn period_text(period: Period) -> (&'static str, &'static str) {
    match period {
        Period::D7 => ("w ostatnich 7 dniach", "poprzednich 7 dni"),
        Period::D30 => ("w ostatnich 30 dniach", "poprzednich 30 dni"),
        Period::Month => ("w bieżącym miesiącu (od 1.)", "tych samych dni poprzedniego miesiąca"),
        Period::PrevMonth => ("w poprzednim miesiącu", "miesiąca przed nim"),
        Period::D90 => ("w ostatnich 90 dniach", "poprzednich 90 dni"),
        Period::D365 => ("w ostatnich 12 miesiącach", "poprzednich 12 miesięcy"),
    }
}

/// What the revenue tile's tip is built from.
pub struct RevenueTip<'a> {
    pub label: &'a str,
    pub daily: &'a [f64],
    pub currency: &'a str,
    pub config: &'a Map<String, Value>,
    pub source: &'a str,
    pub gross: bool,
    pub demo: bool,
    pub error: &'a str,
    pub click: Option<&'a str>,
}

/// The revenue tile's tip: what the total is, what the change compares, where it comes from.
/// "Stripe: 3605 USD netto w ostatnich 30 dniach" / "▲ 6,0% względem poprzednich 30 dni (3401 USD)".
pub fn revenue_tip(o: &RevenueTip) -> Vec<String> {
    let t = today();
    let c = o.config;
    let period = as_period(&cfg_str(c, "period"));
    let format = if cfg_str(c, "format") == "full" {
        MoneyFormat::Full
    } else {
        MoneyFormat::Compact
    };
    let total = period_sum(o.daily, period, t);
    let kind = if !o.gross {
        ""
    } else if cfg_str(c, "value") == "gross" {
        " brutto"
    } else {
        " netto"
    };
    let (now_text, before_text) = period_text(period);
    let mut lines = vec![format!(
        "{}: {}{kind} {now_text}",
        o.label,
        money(total, o.currency, format)
    )];
    let to = as_compare_to(&cfg_str(c, "compareTo"));
    let change = if cfg_on(c, "compare") {
        period_change(o.daily, period, to, t)
    } else {
        None
    };
    if let Some(change) = change {
        let before = compare_sum(o.daily, period, to, t);
        lines.push(format!(
            "{} względem {} ({})",
            change_text(change, 1),
            if to == CompareTo::Year {
                "tego samego okresu rok wcześniej"
            } else {
                before_text
            },
            money(before, o.currency, format)
        ));
    }
    if !o.error.is_empty() {
        lines.push(format!("Błąd odczytu: {}", o.error));
    }
    lines.push(if o.demo {
        format!("Dane przykładowe: podaj klucz w ustawieniach ({})", o.source)
    } else {
        format!("Źródło: {}", o.source)
    });
    if let Some(click) = o.click {
        lines.push(click.to_string());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_data_and_chart_values() {
        let d = demo_daily(90.0, 1.0, 186);
        assert_eq!(d.len(), 186);
        assert!(d.iter().all(|v| *v > 0.0));
        // Deterministic, like the original's (Math.round(90 * (0.75 + 0 + 0.25 * sin(1)²))).
        assert_eq!(d[0], 83.0);
        let t = Day::new(2026, 10, 26);
        assert_eq!(chart_values(&d, Period::D30, t).len(), 30);
        let year = chart_values(&d, Period::D365, t);
        // 186 days of history summed into 31 columns of 6 days.
        assert_eq!(year.len(), 31);
        assert_eq!(year.iter().sum::<f64>(), d.iter().sum::<f64>());
        assert_eq!(demo_series(100.0, 48, 1.0).len(), 48);
    }

    #[test]
    fn texts() {
        assert_eq!(change_text(1.234, 2), "▲ 1,23%");
        assert_eq!(change_text(-0.25, 1), "▼ 0,3%");
        let c = revenue_defaults("bars", json!({ "label": "Stripe", "key": "" }));
        assert_eq!(cfg_str(&c, "chart"), "bars");
        assert_eq!(cfg_str(&c, "label"), "Stripe");
        assert_eq!(compare_of(&c), Some(CompareTo::Previous));
        let d: Vec<f64> = (0..62).map(|i| if i < 31 { 100.0 } else { 110.0 }).collect();
        let lines = revenue_tip(&RevenueTip {
            label: "Stripe",
            daily: &d,
            currency: "usd",
            config: &c,
            source: "API Stripe",
            gross: true,
            demo: false,
            error: "",
            click: Some("Kliknij, aby otworzyć wykres"),
        });
        assert_eq!(lines[0], "Stripe: 3300\u{a0}USD netto w ostatnich 30 dniach");
        assert!(lines[1].starts_with("▲ "), "{}", lines[1]);
        assert!(lines[1].contains("względem poprzednich 30 dni"));
        assert_eq!(lines[2], "Źródło: API Stripe");
    }
}
