//! Port of `src/menu/chart-panel.tsx`: the chart panel of the finance tiles, a flyout above the
//! tile like the taskbar's calendar flyout, with the tile's series over a chosen range, the value
//! under the pointer, a span picked by dragging (or by two clicks) and a second, dimmer line to
//! compare with. The tile hands it a `ChartSource`: how to load each range and comparison, how to
//! format values and what "Użyj na kafelku" saves. Data is read when the panel opens or the range
//! changes (through the providers' caches); nothing polls while it is closed.
//!
//! The panel is activated when it opens (Esc closes it, and so does a click anywhere else: light
//! dismiss). Its state lives here and repaints only this window.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::fluent_glyph;
use super::hover_tip::hide_tip;
use crate::native::dock_window::{Area, DockWindow};
use crate::native::locale_format::{format_date, format_date_picture, format_day_month, format_time};
use crate::native::win32::{cursor_pos, monitor_at};
use crate::net::http::HttpError;
use crate::services::finance_providers::{History, compact_number, fmt_decimal};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::controls::{InputOptions, input_with};
use crate::ui::svg::{LineCap, LineJoin, Svg, circle, line, path, polyline, rect};
use crate::ui::window::{Window, WindowOptions, on_any_press, open};
use crate::ui::{Align, Cursor, El, Justify, Sides, StateStyle, column, pressable, row, svg, text, view};
use crate::util::js_to_fixed;

/// A choice of the panel (a range or a comparison).
#[derive(Clone, Debug, PartialEq)]
pub struct PanelOption {
    pub value: String,
    pub label: String,
}

pub fn option(value: &str, label: &str) -> PanelOption {
    PanelOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

/// "price": a level over time. "sum": daily amounts, drawn accumulated over the range (revenue).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Price,
    Sum,
}

pub type HistoryCb = Box<dyn FnOnce(Result<History, HttpError>)>;
pub type CompareCb = Box<dyn FnOnce(Result<Option<History>, HttpError>)>;
pub type IntradayFn = Rc<dyn Fn(&str) -> bool>;
pub type LoadFn = Rc<dyn Fn(&str, HistoryCb)>;
pub type LoadCompareFn = Rc<dyn Fn(&str, &str, CompareCb)>;
pub type FormatFn = Rc<dyn Fn(f64, &str) -> String>;
pub type ApplyFn = Rc<dyn Fn(&str, &str)>;
/// Money put in less money taken out after one time and up to another (epoch ms).
pub type FlowsFn = Rc<dyn Fn(f64, f64) -> f64>;

/// What the tile shows now, to mark "Użyj na kafelku" as done; no `compare` when the tile cannot keep one.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub range: String,
    pub compare: Option<String>,
}

/// What a tile hands the panel.
#[derive(Clone)]
pub struct ChartSource {
    /// Identity: a second click on the same tile closes the panel.
    pub key: String,
    /// The dock node the panel sits above (the tile's id).
    pub anchor: String,
    pub title: String,
    /// The badge: colour and letter.
    pub brand: (String, String),
    pub mode: Mode,
    pub ranges: Vec<PanelOption>,
    pub range: String,
    /// Always starts with "none".
    pub compares: Vec<PanelOption>,
    pub compare: String,
    /// Lets the user type another symbol to compare with (compare value "sym:<text>"); the text is the placeholder.
    pub symbol_input: Option<String>,
    /// Ranges whose points are minutes or hours apart (dates show the time).
    pub intraday: Option<IntradayFn>,
    pub load: LoadFn,
    pub load_compare: Option<LoadCompareFn>,
    pub format: FormatFn,
    pub source: String,
    pub url: Option<String>,
    /// Saves the range and comparison into the tile's config ("Użyj na kafelku").
    pub apply: Option<ApplyFn>,
    pub applied: Option<Rc<dyn Fn() -> Applied>>,
    /// An account's deposits and withdrawals: a price line's changes leave them out, so money put
    /// in does not show as a gain.
    pub flows: Option<FlowsFn>,
}

/// The change from `from` (at `a`) to `to` (at `b`), less the money moved in between, and that
/// gain against what was invested over the span (the start plus what came in).
fn gain(src: &ChartSource, from: f64, to: f64, a: f64, b: f64) -> (f64, Option<f64>, bool) {
    let moved = src.flows.as_ref().map_or(0.0, |f| f(a, b));
    let delta = to - from - moved;
    let base = from + moved.max(0.0);
    let rel = (base.abs() > f64::EPSILON).then(|| delta / base.abs() * 100.0);
    (delta, rel, moved != 0.0)
}

const TITLE: &str = "WindowsBar Chart";
const WIDTH: f32 = 380.0;
const PAD: f32 = 16.0;
const PLOT_W: f32 = 296.0;
const PLOT_H: f32 = 150.0;
const AXIS_W: f32 = WIDTH - PAD * 2.0 - PLOT_W - 8.0;
const GAP: f32 = 8.0;
/// The panel's surface colour without its alpha (the readout dots' outline).
const SURFACE: &str = "#252b37";
const CHIP_ON: &str = "rgba(var(--ink),0.09)";
const PANEL_ID: &str = "chart-panel";
/// A press that moves this far (logical px) before the release is a drag, not a click.
const DRAG_SLOP: f32 = 3.0;

#[derive(Clone, Debug)]
struct Panel {
    key: String,
    range: String,
    compare: String,
    loading: bool,
    error: String,
    compare_error: String,
    hover: i64,
    a: i64,
    b: i64,
    typed: String,
}

impl Default for Panel {
    fn default() -> Self {
        Panel {
            key: String::new(),
            range: String::new(),
            compare: "none".into(),
            loading: false,
            error: String::new(),
            compare_error: String::new(),
            hover: -1,
            a: -1,
            b: -1,
            typed: String::new(),
        }
    }
}

struct State {
    panel: Panel,
    src: Option<Rc<ChartSource>>,
    main: Option<History>,
    other: Option<History>,
    seq: u64,
    window: Option<Window>,
    shown: bool,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    last_bounds: (i32, i32, i32, i32),
    /// Where a press on the plot began (plot x), and whether it turned into a drag.
    press: Option<f32>,
    dragging: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        panel: Panel::default(),
        src: None,
        main: None,
        other: None,
        seq: 0,
        window: None,
        shown: false,
        size: (0.0, 0.0),
        scale: 1.0,
        area: None,
        cursor_x: 0,
        last_bounds: (0, 0, 0, 0),
        press: None,
        dragging: false,
    });
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Changes the panel and repaints its window.
fn update(f: impl FnOnce(&mut Panel)) {
    with(|s| f(&mut s.panel));
    repaint();
}

fn repaint() {
    if let Some(w) = with(|s| s.window.clone()) {
        w.invalidate();
    }
}

// ---------------------------------------------------------------- formatting

fn when(ms: f64, intraday: bool, long: bool) -> String {
    if intraday {
        return format!("{} {}", format_day_month(ms), format_time(ms, false, false));
    }
    if long {
        return format_date_picture(ms, "ddd, d MMM yyyy").replace(".,", ",");
    }
    format_date(ms, false)
}

/// An axis label: short, without the currency (the header and the readout carry it).
fn axis_text(value: f64) -> String {
    let v = value.abs();
    if v == 0.0 {
        return "0".into();
    }
    if v >= 10_000.0 {
        return compact_number(value);
    }
    let digits = if v >= 100.0 {
        0
    } else if v >= 1.0 {
        2
    } else {
        4
    };
    fmt_decimal(value, digits, digits)
}

fn pct(value: f64) -> String {
    format!(
        "{}{}%",
        if value >= 0.0 { "+" } else { "−" },
        js_to_fixed(value.abs(), 2).replace('.', ",")
    )
}

// ---------------------------------------------------------------- data

fn cumulative(values: &[f64]) -> Vec<f64> {
    let mut total = 0.0;
    values
        .iter()
        .map(|v| {
            total += v;
            total
        })
        .collect()
}

/// What the chart draws: the main values, the comparison's (rebased onto the main line for another
/// symbol) and the dates.
struct Series {
    raw: Vec<f64>,
    values: Vec<f64>,
    compare: Option<Vec<f64>>,
    at: Vec<f64>,
    currency: String,
    intraday: bool,
}

fn series() -> Option<Series> {
    with(|s| {
        let src = s.src.as_ref()?;
        let main = s.main.as_ref()?;
        if main.points.is_empty() {
            return None;
        }
        let sum = src.mode == Mode::Sum;
        let raw: Vec<f64> = main.points.iter().map(|p| p.v).collect();
        let values = if sum { cumulative(&raw) } else { raw.clone() };
        let mut compare = None;
        if let Some(other) = s.other.as_ref().filter(|o| o.points.len() > 1) {
            let o: Vec<f64> = other.points.iter().map(|p| p.v).collect();
            let mut c = if sum { cumulative(&o) } else { o };
            // Another symbol is in another unit: lay it over the main line from the same start (a % comparison).
            if s.panel.compare.starts_with("sym:") && c[0] != 0.0 {
                let k = values[0] / c[0];
                c = c.iter().map(|v| v * k).collect();
            }
            compare = Some(c);
        }
        Some(Series {
            raw,
            values,
            compare,
            at: main.points.iter().map(|p| p.at).collect(),
            currency: main.currency.clone(),
            intraday: src.intraday.as_ref().is_some_and(|f| f(&s.panel.range)),
        })
    })
}

fn load(with_main: bool) {
    let Some(src) = with(|s| s.src.clone()) else { return };
    let (id, range, compare, current) = with(|s| {
        s.seq += 1;
        s.panel.loading = true;
        s.panel.compare_error.clear();
        if with_main {
            s.panel.error.clear();
        }
        (s.seq, s.panel.range.clone(), s.panel.compare.clone(), s.main.clone())
    });
    repaint();
    let s2 = src.clone();
    let finish = move |result: Result<(Option<History>, Option<History>), HttpError>| {
        let current = with(|s| s.seq == id && s.src.as_ref().is_some_and(|x| Rc::ptr_eq(x, &s2)));
        if !current {
            return;
        }
        with(|s| {
            match result {
                Ok((m, o)) => {
                    s.main = m;
                    s.other = o;
                }
                Err(e) => {
                    s.panel.error = if e.message.split(|c: char| !c.is_ascii_digit()).any(|w| w == "404") {
                        "Nie znaleziono symbolu".into()
                    } else {
                        "Brak połączenia ze źródłem".into()
                    };
                    s.main = None;
                    s.other = None;
                }
            }
            s.panel.loading = false;
        });
        repaint();
    };
    let main_src = src.clone();
    let main_range = range.clone();
    crate::services::finance_providers::join(
        move |cb: Box<dyn FnOnce(Result<Option<History>, HttpError>)>| {
            if with_main {
                (main_src.load)(&main_range, Box::new(move |r| cb(r.map(Some))));
            } else {
                cb(Ok(current));
            }
        },
        move |cb: Box<dyn FnOnce(Result<Option<History>, HttpError>)>| match (&src.load_compare, compare.as_str()) {
            (Some(lc), c) if c != "none" => lc(
                &range,
                c,
                Box::new(move |r| match r {
                    Ok(h) => cb(Ok(h)),
                    Err(e) => {
                        let text = if e.message.contains("404") {
                            "nie znaleziono"
                        } else {
                            "brak danych"
                        };
                        update(|p| p.compare_error = text.into());
                        cb(Ok(None));
                    }
                }),
            ),
            _ => cb(Ok(None)),
        },
        finish,
    );
}

/// Shows `source` in the panel (and loads it); the flyout opens with open_chart_panel.
pub fn set_chart_source(source: ChartSource) {
    let source = Rc::new(source);
    with(|s| {
        let same = s.src.as_ref().is_some_and(|x| x.key == source.key);
        if !same {
            s.main = None;
            s.other = None;
            s.panel.typed.clear();
        }
        s.panel.key = source.key.clone();
        s.panel.range = source.range.clone();
        s.panel.compare = if source.compare.is_empty() {
            "none".into()
        } else {
            source.compare.clone()
        };
        s.panel.a = -1;
        s.panel.b = -1;
        s.panel.hover = -1;
        s.src = Some(source);
    });
    load(true);
}

fn pick_range(range: &str) {
    let same = with(|s| s.panel.range == range);
    if same {
        return;
    }
    with(|s| {
        s.panel.range = range.to_string();
        s.panel.a = -1;
        s.panel.b = -1;
    });
    load(true);
}

fn pick_compare(compare: &str) {
    let same = with(|s| s.panel.compare == compare);
    if same {
        return;
    }
    with(|s| s.panel.compare = compare.to_string());
    if compare == "none" {
        with(|s| {
            s.other = None;
            s.panel.compare_error.clear();
        });
        repaint();
        return;
    }
    load(false);
}

// ---------------------------------------------------------------- pointer

fn index_at(x: f32, n: usize) -> i64 {
    if n < 2 {
        return 0;
    }
    ((x / PLOT_W * (n - 1) as f32).round() as i64).clamp(0, n as i64 - 1)
}

fn count() -> usize {
    with(|s| s.main.as_ref().map_or(0, |m| m.points.len()))
}

fn on_hover(x: f32) {
    let i = index_at(x, count());
    if with(|s| s.panel.hover) != i {
        update(|p| p.hover = i);
    }
}

/// A press on the plot: the start of a click or of a drag. A drag released outside the plot
/// (no click came) is finished here.
fn on_press(x: f32) {
    with(|s| {
        if s.dragging && s.panel.b == s.panel.a {
            s.panel.b = -1;
        }
        s.dragging = false;
        s.press = Some(x);
    });
}

/// The press moved: past a few px it picks a span from the press to the pointer.
fn on_drag(x: f32) {
    let n = count();
    let changed = with(|s| {
        let Some(start) = s.press else { return false };
        if !s.dragging {
            if (x - start).abs() < DRAG_SLOP {
                return false;
            }
            s.dragging = true;
            s.panel.a = index_at(start, n);
            s.panel.b = s.panel.a;
        }
        let b = index_at(x.clamp(0.0, PLOT_W), n);
        s.panel.b = b;
        s.panel.hover = b;
        true
    });
    if changed {
        repaint();
    }
}

fn on_click_plot() {
    with(|s| {
        s.press = None;
        if s.dragging {
            s.dragging = false;
            if s.panel.b == s.panel.a {
                s.panel.b = -1;
            }
            return;
        }
        let i = s.panel.hover;
        if i < 0 {
            return;
        }
        if s.panel.a >= 0 && s.panel.b < 0 {
            if i != s.panel.a {
                s.panel.b = i;
            }
        } else {
            s.panel.a = i;
            s.panel.b = -1;
        }
    });
    repaint();
}

// ---------------------------------------------------------------- view

fn nowrap(content: String, size: f32, weight: u16, color: &str) -> El {
    text(content).s(|s| s.font_size(size).weight(weight).fg(color).nowrap())
}

fn chip(label: &str, on: bool, id: String, on_click: impl Fn() + 'static) -> El {
    pressable()
        .id(id)
        .on_click(on_click)
        .s(|s| {
            s.h(26)
                .padding(Sides::x(9.0))
                .radius(4)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(Cursor::Pointer)
                .bg(if on { CHIP_ON } else { "rgba(var(--ink),0)" })
                .hover(StateStyle::new().bg(if on {
                    "rgba(var(--ink),0.12)"
                } else {
                    "rgba(var(--ink),0.06)"
                }))
        })
        .child(nowrap(
            label.to_string(),
            12.0,
            if on { 600 } else { 400 },
            if on { ui::TEXT } else { ui::MUTED },
        ))
}

fn button(
    label: &str,
    accent: bool,
    disabled: bool,
    glyph: Option<u32>,
    id: &str,
    on_click: impl Fn() + 'static,
) -> El {
    let lit = accent && !disabled;
    let mut b = pressable().id(id.to_string());
    if !disabled {
        b = b.on_click(on_click);
    }
    let fg = if lit { "#fff" } else { ui::TEXT };
    b.s(|s| {
        let s = s
            .row()
            .gap(6)
            .h(30)
            .padding(Sides::x(12.0))
            .radius(4)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(if disabled { Cursor::Default } else { Cursor::Pointer })
            .opacity(if disabled { 0.55 } else { 1.0 })
            .bg(if lit { ui::BLUE } else { "rgba(var(--ink),0.06)" })
            .border_width(1)
            .border_color(if lit {
                "rgba(var(--ink),0.12)"
            } else {
                "rgba(var(--ink),0.07)"
            });
        if disabled {
            s
        } else {
            s.hover(StateStyle::new().bg(if accent {
                "var(--accent)"
            } else {
                "rgba(var(--ink),0.1)"
            }))
        }
    })
    .child(glyph.map(|g| fluent_glyph(g, 12.0, fg)))
    .child(nowrap(label.to_string(), 12.0, if accent { 600 } else { 400 }, fg))
}

fn compare_label() -> String {
    with(|s| {
        let c = &s.panel.compare;
        if let Some(sym) = c.strip_prefix("sym:") {
            return sym.to_string();
        }
        s.src
            .as_ref()
            .and_then(|src| src.compares.iter().find(|o| &o.value == c))
            .map(|o| o.label.to_lowercase())
            .unwrap_or_default()
    })
}

fn header(src: &ChartSource, d: Option<&Series>) -> El {
    let (loading, demo, range) = with(|s| {
        (
            s.panel.loading,
            s.main.as_ref().is_some_and(|m| m.demo),
            s.panel.range.clone(),
        )
    });
    let range_label = src
        .ranges
        .iter()
        .find(|r| r.value == range)
        .map(|r| r.label.clone())
        .unwrap_or_default();
    let mut value = String::new();
    // (absolute, relative, what it compares)
    let mut change: Option<(f64, Option<f64>, String)> = None;
    if let Some(d) = d {
        let last = d.values[d.values.len() - 1];
        value = (src.format)(last, &d.currency);
        if src.mode == Mode::Price {
            let first = d.values[0];
            let (delta, rel, moved) = gain(src, first, last, d.at[0], d.at[d.at.len() - 1]);
            // Deposits and withdrawals left out: what is left is the gain.
            let what = if moved {
                format!("zysk w {range_label}")
            } else {
                format!("w {range_label}")
            };
            change = Some((delta, rel, what));
        } else if let Some(c) = &d.compare {
            let before = c[c.len() - 1];
            let rel = (before != 0.0).then(|| (last - before) / before.abs() * 100.0);
            change = Some((last - before, rel, format!("vs {}", compare_label())));
        }
    }
    let up = change.as_ref().map_or(0.0, |c| c.0) >= 0.0;
    let (color, letter) = &src.brand;
    let mut top = row()
        .s(|s| s.align(Align::Center).gap(8).h(20))
        .child(
            view()
                .s(|s| {
                    s.w(18)
                        .h(18)
                        .radius(9)
                        .bg(color.as_str())
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .shrink(0)
                })
                .child(text(letter.clone()).s(|s| s.font_size(11).weight(800).fg("#fff").line_height(1.0))),
        )
        .child(text(src.title.clone()).s(|s| {
            s.font_size(13)
                .weight(600)
                .fg(ui::TEXT)
                .flex(1)
                .min_w(0)
                .nowrap()
                .clip()
                .ellipsis()
        }));
    if demo {
        top = top.child(text("dane przykładowe").s(|s| s.font_size(11).fg(ui::FAINT)));
    }
    if loading {
        top = top.child(text("wczytywanie…").s(|s| s.font_size(11).fg(ui::MUTED)));
    }
    let mut second = row().s(|s| s.align(Align::End).gap(10).h(30)).child(
        text(if value.is_empty() { "—".to_string() } else { value }).s(|s| {
            s.font_size(22)
                .weight(600)
                .fg(ui::TEXT)
                .tabular()
                .line_height(1.2)
                .nowrap()
                .shrink(0)
        }),
    );
    if let (Some((abs, rel, what)), Some(d)) = (change, d) {
        let delta = format!(
            "{} {}{}",
            if up { "▲" } else { "▼" },
            (src.format)(abs.abs(), &d.currency),
            rel.map_or(String::new(), |r| format!(" ({})", pct(r)))
        );
        second = second
            .child(text(delta).s(|s| {
                s.font_size(12)
                    .weight(600)
                    .fg(if up { ui::GREEN } else { ui::DANGER })
                    .tabular()
                    .margin(Sides::all(0.0).bottom(4.0))
                    .nowrap()
                    .shrink(0)
            }))
            .child(text(what).s(|s| {
                s.font_size(12)
                    .fg(ui::MUTED)
                    .margin(Sides::all(0.0).bottom(4.0))
                    .nowrap()
                    .min_w(0)
                    .clip()
                    .ellipsis()
            }));
    }
    column().s(|s| s.gap(2)).child(top).child(second)
}

struct Part {
    text: String,
    color: Option<&'static str>,
    bold: bool,
}

fn part(text: impl Into<String>) -> Part {
    Part {
        text: text.into(),
        color: None,
        bold: false,
    }
}

fn muted(text: impl Into<String>) -> Part {
    Part {
        text: text.into(),
        color: Some(ui::MUTED),
        bold: false,
    }
}

/// The line under the header: the point under the pointer, the picked span, or how to pick one.
fn readout(src: &ChartSource, d: &Series) -> El {
    let f = |v: f64| (src.format)(v, &d.currency);
    let sum = src.mode == Mode::Sum;
    let (a, b, hover, compare) = with(|s| (s.panel.a, s.panel.b, s.panel.hover, s.panel.compare.clone()));
    let (first, second, clear): (Vec<Part>, Vec<Part>, bool) = if a >= 0 && b >= 0 {
        let (lo, hi) = (a.min(b) as usize, a.max(b) as usize);
        let from = if sum { d.values[lo] - d.raw[lo] } else { d.values[lo] };
        let to = d.values[hi];
        let (delta, rel) = if sum {
            (to - from, (from != 0.0).then(|| (to - from) / from.abs() * 100.0))
        } else {
            let (delta, rel, _) = gain(src, from, to, d.at[lo], d.at[hi]);
            (delta, rel)
        };
        let rel = rel.map_or(String::new(), |r| format!(" ({})", pct(r)));
        (
            vec![part(format!(
                "od {} do {}{}",
                when(d.at[lo], d.intraday, false),
                when(d.at[hi], d.intraday, false),
                if sum { " (narastająco)" } else { "" }
            ))],
            vec![
                Part {
                    text: format!("{} → {}", f(from), f(to)),
                    color: None,
                    bold: true,
                },
                Part {
                    text: format!("Δ {}{}{rel}", if delta >= 0.0 { "+" } else { "−" }, f(delta.abs())),
                    color: Some(if delta >= 0.0 { ui::GREEN } else { ui::DANGER }),
                    bold: true,
                },
            ],
            true,
        )
    } else if a >= 0 {
        (
            vec![part(format!("od {} do …", when(d.at[a as usize], d.intraday, false)))],
            vec![muted("Kliknij inny punkt wykresu")],
            true,
        )
    } else if hover >= 0 && (hover as usize) < d.values.len() {
        let i = hover as usize;
        let mut second = Vec::new();
        if sum {
            second.push(muted(format!("w tym dniu {}", f(d.raw[i]))));
        }
        if let Some(c) = &d.compare {
            let j = ((i as f64 / (d.values.len() - 1).max(1) as f64) * (c.len() - 1) as f64).round() as usize;
            if compare.starts_with("sym:") {
                let mine = if d.values[0] != 0.0 {
                    (d.values[i] / d.values[0] - 1.0) * 100.0
                } else {
                    0.0
                };
                let theirs = if c[0] != 0.0 { (c[j] / c[0] - 1.0) * 100.0 } else { 0.0 };
                let me = src.title.split('/').next().unwrap_or("");
                second.push(muted(format!(
                    "{me} {} · {} {} od początku",
                    pct(mine),
                    compare_label(),
                    pct(theirs)
                )));
            } else {
                second.push(muted(format!("{}: {}", compare_label(), f(c[j]))));
            }
        }
        (
            vec![
                part(when(d.at[i], d.intraday, true)),
                Part {
                    text: f(d.values[i]),
                    color: None,
                    bold: true,
                },
            ],
            second,
            false,
        )
    } else {
        (
            vec![muted("Najedź wskaźnikiem, aby zobaczyć wartości")],
            vec![muted("Przeciągnij (lub kliknij dwa punkty), aby porównać daty")],
            false,
        )
    };
    let line = |parts: Vec<Part>| {
        row()
            .s(|s| s.h(15).align(Align::Center).gap(8).min_w(0).clip())
            .children(parts.into_iter().map(|p| {
                text(p.text).s(|s| {
                    s.font_size(11)
                        .weight(if p.bold { 600 } else { 400 })
                        .fg(p.color.unwrap_or(ui::TEXT))
                        .tabular()
                        .nowrap()
                        .shrink(if p.bold { 0.0 } else { 1.0 })
                        .clip()
                        .ellipsis()
                })
            }))
    };
    let mut out = row().s(|s| s.align(Align::Center).gap(6).h(32)).child(
        column()
            .s(|s| s.flex(1).min_w(0).gap(2))
            .child(line(first))
            .child(line(second)),
    );
    if clear {
        out = out.child(
            pressable()
                .on_click(|| {
                    update(|p| {
                        p.a = -1;
                        p.b = -1;
                    })
                })
                .s(|s| {
                    s.w(22)
                        .h(22)
                        .radius(4)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .cursor(Cursor::Pointer)
                        .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                })
                // Cancel.
                .child(fluent_glyph(0xe711, 10.0, ui::MUTED)),
        );
    }
    out
}

fn plot(src: &ChartSource, d: &Series) -> El {
    let n = d.values.len();
    let sum = src.mode == Mode::Sum;
    let all = d.values.iter().chain(d.compare.iter().flatten()).copied();
    let mut min = all.clone().fold(f64::INFINITY, f64::min);
    let max = all.fold(f64::NEG_INFINITY, f64::max);
    if sum {
        min = min.min(0.0);
    }
    let span = if max - min != 0.0 {
        max - min
    } else if max.abs() != 0.0 {
        max.abs()
    } else {
        1.0
    };
    let pad = span * 0.08;
    let lo = if sum && min == 0.0 { 0.0 } else { min - pad };
    let hi = max + pad;
    let (top, bottom) = (4.0f64, PLOT_H as f64 - 4.0);
    let y = |v: f64| top + (1.0 - (v - lo) / if hi - lo != 0.0 { hi - lo } else { 1.0 }) * (bottom - top);
    let x = |i: usize, len: usize| {
        if len < 2 {
            PLOT_W as f64 / 2.0
        } else {
            i as f64 / (len - 1) as f64 * PLOT_W as f64
        }
    };
    let reference = if sum {
        d.compare.as_ref().and_then(|c| c.last().copied()).unwrap_or(0.0)
    } else {
        d.values[0]
    };
    let up = d.values[n - 1] >= reference;
    let color = if up { ui::GREEN } else { ui::DANGER };
    let fx = |v: f64| js_to_fixed(v, 1);
    let line_pts = d
        .values
        .iter()
        .enumerate()
        .map(|(i, v)| format!("{},{}", fx(x(i, n)), fx(y(*v))))
        .collect::<Vec<_>>()
        .join(" ");
    let area = format!(
        "M 0 {bottom} L {} L {PLOT_W} {bottom} Z",
        d.values
            .iter()
            .enumerate()
            .map(|(i, v)| format!("{} {}", fx(x(i, n)), fx(y(*v))))
            .collect::<Vec<_>>()
            .join(" L ")
    );
    let cmp = d.compare.as_ref().map(|c| {
        c.iter()
            .enumerate()
            .map(|(i, v)| format!("{},{}", fx(x(i, c.len())), fx(y(*v))))
            .collect::<Vec<_>>()
            .join(" ")
    });
    let (pa, pb, h) = with(|s| (s.panel.a, s.panel.b, s.panel.hover));
    let (a, b) = if pa >= 0 {
        let other = if pb >= 0 { pb } else { pa };
        (pa.min(other), pa.max(other))
    } else {
        (-1, -1)
    };
    let hj = match (&d.compare, h >= 0) {
        (Some(c), true) => ((h as f64 / (n - 1).max(1) as f64) * (c.len() - 1) as f64).round() as i64,
        _ => -1,
    };
    let (w, ph) = (PLOT_W, PLOT_H);
    let xf = |i: i64| x(i as usize, n) as f32;
    let yf = |v: f64| y(v) as f32;
    let mut s = Svg::with_box([0.0, 0.0, w, ph]);
    for t in [0.25, 0.5, 0.75] {
        let gy = (top + t * (bottom - top)) as f32;
        s = s.shape(line(0.0, gy, w, gy).stroke("rgba(var(--ink),0.06)").stroke_width(1.0));
    }
    let base = bottom as f32 + 0.5;
    s = s.shape(
        line(0.0, base, w, base)
            .stroke("rgba(var(--ink),0.14)")
            .stroke_width(1.0),
    );
    if a >= 0 {
        s = s.shape(
            rect(xf(a), 0.0, (xf(b) - xf(a)).max(1.0), ph)
                .fill(ui::BLUE)
                .fill_opacity(0.16)
                .stroke("none"),
        );
    }
    s = s.shape(path(&area).fill(color).fill_opacity(0.1).stroke("none"));
    if let Some(cmp) = &cmp {
        s = s.shape(
            polyline(cmp)
                .fill("none")
                .stroke("rgba(var(--ink),0.45)")
                .stroke_width(1.4)
                .dash("4 3")
                .join(LineJoin::Round),
        );
    }
    s = s.shape(
        polyline(&line_pts)
            .fill("none")
            .stroke(color)
            .stroke_width(1.8)
            .join(LineJoin::Round)
            .cap(LineCap::Round),
    );
    if a >= 0 {
        s = s.shape(line(xf(a), 0.0, xf(a), ph).stroke(ui::BLUE).stroke_width(1.0));
    }
    if b >= 0 && b != a {
        s = s.shape(line(xf(b), 0.0, xf(b), ph).stroke(ui::BLUE).stroke_width(1.0));
    }
    if a >= 0 {
        let ia = a as usize;
        let v = if sum { d.values[ia] - d.raw[ia] } else { d.values[ia] };
        s = s.shape(circle(xf(a), yf(v), 3.0).fill(ui::BLUE).stroke("none"));
    }
    if b >= 0 && b != a {
        s = s.shape(
            circle(xf(b), yf(d.values[b as usize]), 3.0)
                .fill(ui::BLUE)
                .stroke("none"),
        );
    }
    if h >= 0 && (h as usize) < n {
        s = s.shape(
            line(xf(h), 0.0, xf(h), ph)
                .stroke("rgba(var(--ink),0.35)")
                .stroke_width(1.0),
        );
    }
    if let (Some(c), true) = (&d.compare, hj >= 0 && (h as usize) < n) {
        s = s.shape(
            circle(xf(h), yf(c[hj as usize]), 2.5)
                .fill("rgba(var(--ink),0.7)")
                .stroke("none"),
        );
    }
    if h >= 0 && (h as usize) < n {
        s = s.shape(
            circle(xf(h), yf(d.values[h as usize]), 3.5)
                .fill(color)
                .stroke(SURFACE)
                .stroke_width(1.5),
        );
    } else {
        s = s.shape(
            circle(xf(n as i64 - 1), yf(d.values[n - 1]), 3.0)
                .fill(color)
                .stroke("none"),
        );
    }
    svg(s, w, ph)
}

fn chart(src: &ChartSource) -> El {
    let Some(d) = series() else {
        let (error, loading) = with(|s| (s.panel.error.clone(), s.panel.loading));
        let message = if !error.is_empty() {
            error.clone()
        } else if loading {
            "Wczytywanie…".into()
        } else {
            "Brak danych dla tego okresu".into()
        };
        return view()
            .s(|s| {
                s.h(PLOT_H + 18.0 + 20.0)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .gap(6)
            })
            .child(text(message).s(|s| {
                s.font_size(12)
                    .fg(if error.is_empty() { ui::MUTED } else { ui::DANGER })
            }));
    };
    let all = d.values.iter().chain(d.compare.iter().flatten()).copied();
    let max = all.clone().fold(f64::NEG_INFINITY, f64::max);
    let min = all.fold(if src.mode == Mode::Sum { 0.0 } else { f64::INFINITY }, f64::min);
    let axis = |v: f64| text(axis_text(v)).s(|s| s.font_size(10).fg(ui::MUTED).tabular().nowrap());
    column()
        .s(|s| s.gap(4))
        .child(readout(src, &d))
        .child(
            row()
                .s(|s| s.gap(8).align(Align::Start))
                .child(
                    pressable()
                        .id("cp-plot")
                        .on_pointer_move(|e| on_hover(e.local_x))
                        .on_pointer_leave(|| update(|p| p.hover = -1))
                        .on_pointer_down(|e| on_press(e.local_x))
                        .on_drag(|e| on_drag(e.local_x))
                        .on_click(on_click_plot)
                        .s(|s| s.w(PLOT_W).h(PLOT_H).cursor(Cursor::Crosshair).shrink(0))
                        .child(plot(src, &d)),
                )
                .child(
                    column()
                        .s(|s| s.w(AXIS_W).h(PLOT_H).justify(Justify::Between).shrink(0))
                        .child(axis(max))
                        .child(axis(min)),
                ),
        )
        .child(
            row()
                .s(|s| s.w(PLOT_W).justify(Justify::Between))
                .child(text(when(d.at[0], d.intraday, false)).s(|s| s.font_size(10).fg(ui::MUTED).tabular()))
                .child(
                    text(when(d.at[d.at.len() - 1], d.intraday, false)).s(|s| s.font_size(10).fg(ui::MUTED).tabular()),
                ),
        )
}

fn compare_row(src: &ChartSource) -> Option<El> {
    if src.compares.len() < 2 && src.symbol_input.is_none() {
        return None;
    }
    let (compare, error) = with(|s| (s.panel.compare.clone(), s.panel.compare_error.clone()));
    let mut chips = row()
        .s(|s| s.align(Align::Center).gap(2).wrap(true).row_gap(4))
        .children(src.compares.iter().map(|o| {
            let value = o.value.clone();
            chip(&o.label, compare == o.value, format!("cp-cmp-{}", o.value), move || {
                pick_compare(&value)
            })
        }));
    // Any other symbol: typed, Enter compares it ("sym:SOL"). Chosen, the box is marked like a chip.
    if let Some(placeholder) = &src.symbol_input {
        let typed_on = compare.starts_with("sym:") && !src.compares.iter().any(|o| o.value == compare);
        let typed = with(|s| s.panel.typed.clone());
        let options = InputOptions {
            max_len: Some(16),
            on_submit: Some(Rc::new(|v: String| {
                let t = v.trim().to_uppercase();
                if !t.is_empty() {
                    pick_compare(&format!("sym:{t}"));
                }
            })),
            height: 26.0,
            font: 12.0,
            pad: 8.0,
            style: Some(
                crate::ui::Style::new()
                    .w(96)
                    .margin(Sides::all(0.0).left(4.0))
                    .radius(4)
                    .bg(if typed_on { CHIP_ON } else { "rgba(var(--ink),0.05)" })
                    .border_width(1)
                    .border_color(if typed_on { ui::BLUE } else { "rgba(var(--ink),0.08)" }),
            ),
            ..InputOptions::default()
        };
        chips = chips.child(input_with("cp-symbol", &typed, placeholder, options, |v| {
            update(|p| p.typed = v)
        }));
    }
    if !error.is_empty() {
        chips = chips.child(text(error).s(|s| s.font_size(11).fg(ui::DANGER).margin(Sides::all(0.0).left(6.0))));
    }
    Some(
        column()
            .s(|s| s.gap(4))
            .child(text("Porównaj z").s(|s| s.font_size(11).fg(ui::MUTED)))
            .child(chips),
    )
}

fn footer(src: &Rc<ChartSource>) -> El {
    let (range, compare, main) = with(|s| {
        (
            s.panel.range.clone(),
            s.panel.compare.clone(),
            s.main.as_ref().map(|m| (m.demo, m.as_of)),
        )
    });
    let applied = src.applied.as_ref().map(|f| f());
    let in_use = applied
        .as_ref()
        .is_some_and(|a| a.range == range && a.compare.as_ref().is_none_or(|c| *c == compare));
    let stamp = match main {
        Some((true, _)) => "dane przykładowe".to_string(),
        Some((false, at)) => format!("dane z {}", when(at, true, false)),
        None => String::new(),
    };
    let mut buttons = row().s(|s| s.align(Align::Center).gap(8).justify(Justify::End));
    if let Some(url) = src.url.clone() {
        // OpenInNewWindow.
        buttons = buttons.child(button(
            "Otwórz w witrynie",
            false,
            false,
            Some(0xe8a7),
            "cp-site",
            move || launch(&url),
        ));
    }
    if let Some(apply) = src.apply.clone() {
        buttons = buttons.child(button(
            if in_use {
                "Używane na kafelku"
            } else {
                "Użyj na kafelku"
            },
            true,
            in_use,
            // CheckMark.
            in_use.then_some(0xe73e),
            "cp-apply",
            move || {
                let (r, c) = with(|s| (s.panel.range.clone(), s.panel.compare.clone()));
                apply(&r, &c);
                repaint();
            },
        ));
    }
    column()
        .s(|s| s.gap(8))
        .child(view().s(|s| s.h(1).bg("rgba(var(--ink),0.07)")))
        .child(
            row().s(|s| s.align(Align::Center).gap(8)).child(
                text(if stamp.is_empty() {
                    src.source.clone()
                } else {
                    format!("{} · {stamp}", src.source)
                })
                .s(|s| {
                    s.font_size(11)
                        .fg(ui::MUTED)
                        .flex(1)
                        .min_w(0)
                        .nowrap()
                        .clip()
                        .ellipsis()
                }),
            ),
        )
        .child(buttons)
}

/// The panel's content.
pub fn chart_panel() -> El {
    let Some(src) = with(|s| s.src.clone()) else {
        return view().s(|s| s.w(WIDTH));
    };
    let d = series();
    let range = with(|s| s.panel.range.clone());
    column()
        .id(PANEL_ID)
        .on_size(|w, h| crate::rt::post(move || resized(w, h)))
        .s(|s| {
            s.align_self(Align::Start)
                .shrink(0)
                .w(WIDTH)
                .gap(12)
                .padding(PAD)
                .radius(8)
                .bg(crate::theme::menu_background())
                .border_width(1)
                .border_color("rgba(var(--ink),0.08)")
        })
        .child(header(&src, d.as_ref()))
        .child(row().s(|s| s.gap(2).wrap(true)).children(src.ranges.iter().map(|r| {
            let value = r.value.clone();
            chip(&r.label, range == r.value, format!("cp-range-{}", r.value), move || {
                pick_range(&value)
            })
        })))
        .child(chart(&src))
        .child(compare_row(&src))
        .child(footer(&src))
}

// ---------------------------------------------------------------- the flyout window

fn flyout_view() -> El {
    view().child(chart_panel())
}

fn resized(w: f32, h: f32) {
    let shown = with(|s| {
        s.size = (w, h);
        s.shown
    });
    if shown {
        place();
    }
}

/// Above the dock, centred on the tile, kept on screen.
fn place() {
    let (win, (w, h), scale, area, cursor_x, anchor) = with(|s| {
        (
            s.window.clone(),
            s.size,
            s.scale,
            s.area,
            s.cursor_x,
            s.src.as_ref().map(|x| x.anchor.clone()),
        )
    });
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 {
        return;
    }
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    let center = anchor.as_deref().and_then(DockWindow::node_center).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(anchor.as_deref(), width, height, gap, area, Some(center), 56.0);
    let changed = with(|s| {
        let changed = s.last_bounds != (x, y, width, height);
        s.last_bounds = (x, y, width, height);
        changed
    });
    if changed {
        win.set_bounds(x, y, width, height);
    }
}

fn window() -> Option<Window> {
    if let Some(w) = with(|s| s.window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: (WIDTH + 40.0) as i32,
            height: 520,
            topmost: true,
            tool: true,
            visible: false,
            ..Default::default()
        },
        flyout_view,
    );
    let window = match made {
        Ok(w) => w,
        Err(error) => {
            crate::log::write(format_args!("[chart-panel] {error}"));
            return None;
        }
    };
    window.on_key(|vk| {
        if vk == VK_ESCAPE.0 as u32 {
            close_chart_panel();
        }
    });
    // Light dismiss: the panel is activated when it opens, so a click in another app or on the
    // desktop takes the focus from it.
    window.on_activate(|active, _| {
        if active || !chart_panel_open() {
            return;
        }
        let anchor = with(|s| s.src.as_ref().map(|x| x.anchor.clone()));
        // The pointer on the opening tile: the same press, which toggles it itself.
        if anchor.is_some_and(|a| DockWindow::pointer_on(&a)) {
            return;
        }
        close_chart_panel();
    });
    // The dock takes no activation: a press on it closes the panel here, except on the tile that
    // opened it (that click's toggle puts it away).
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        if hwnd == own || !chart_panel_open() {
            return;
        }
        let anchor = with(|s| s.src.as_ref().map(|x| x.anchor.clone()));
        if let Some(anchor) = anchor
            && (DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor))
        {
            return;
        }
        close_chart_panel();
    }));
    with(|s| s.window = Some(window.clone()));
    Some(window)
}

/// Creates the panel window once, hidden, so the first click opens it without delay.
pub fn init_chart_panel() {
    let _ = window();
}

/// Opens the panel above `source`'s tile and loads it.
pub fn open_chart_panel(source: ChartSource) {
    let Some(win) = window() else { return };
    hide_tip();
    set_chart_source(source);
    let (cx, cy) = cursor_pos();
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    with(|s| {
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
    });
    // Laid out now, before placing, so it never flashes at the old size.
    win.render_now();
    if let Some(r) = win.rect_of(PANEL_ID) {
        with(|s| s.size = (r.w, r.h));
    }
    with(|s| {
        s.shown = true;
        s.last_bounds = (0, 0, 0, 0);
    });
    place();
    win.show(true);
    win.render_now();
    // Development screenshots open it without taking the focus from the app in front.
    let capture = cfg!(debug_assertions) && std::env::var_os("WINDOWSBAR_RS_CAPTURE_CHART").is_some();
    if !capture {
        super::activate_popup(&win);
    }
}

pub fn close_chart_panel() {
    let (win, shown) = with(|s| {
        let shown = std::mem::take(&mut s.shown);
        s.last_bounds = (0, 0, 0, 0);
        s.panel.key.clear();
        (s.window.clone(), shown)
    });
    if shown && let Some(w) = win {
        w.show(false);
    }
}

pub fn chart_panel_open() -> bool {
    with(|s| s.shown)
}

/// Development: the pointer over the plot at `fraction` of its width (screenshots and tests).
#[cfg(any(debug_assertions, test))]
pub fn hover_fraction(fraction: f32) {
    on_hover(PLOT_W * fraction);
}

/// Opens the panel for `source`, or closes it when it already shows that tile (a second click on the tile).
pub fn toggle_chart_panel(source: ChartSource) {
    if with(|s| s.shown && s.panel.key == source.key) {
        return close_chart_panel();
    }
    open_chart_panel(source);
}

/// The panel window, for screenshots in development.
#[cfg(debug_assertions)]
pub fn window_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    with(|s| s.window.as_ref().map(Window::hwnd))
}

/// Development: `WINDOWSBAR_RS_CAPTURE_CHART=out.png` opens the panel of the first finance tile
/// that asks (`source`) shortly before the dock's own capture and writes it to that file. With
/// `WINDOWSBAR_RS_CAPTURE_CHART_TYPE=SOL` it types that symbol into "Porównaj z" and presses Enter
/// first (the panel then opens 6 s before the dock's capture, so its prices have time to load).
#[cfg(debug_assertions)]
pub fn capture_on_start(source: impl Fn() -> ChartSource + 'static) {
    use std::cell::Cell;
    thread_local! {
        static ASKED: Cell<bool> = const { Cell::new(false) };
    }
    let Ok(path) = std::env::var("WINDOWSBAR_RS_CAPTURE_CHART") else {
        return;
    };
    if ASKED.with(|a| a.replace(true)) {
        return;
    }
    let wait = std::env::var("WINDOWSBAR_RS_CAPTURE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(2500);
    let typed = std::env::var("WINDOWSBAR_RS_CAPTURE_CHART_TYPE").ok();
    let lead = if typed.is_some() { 6000 } else { 2000 };
    crate::rt::set_timeout(wait.saturating_sub(lead), move || {
        open_chart_panel(source());
        // Hover the middle of the plot, so the readout shows a value.
        crate::rt::set_timeout(1200, move || {
            if let (Some(w), Some(r)) = (
                with(|s| s.window.clone()),
                with(|s| s.window.clone()).and_then(|w| w.rect_of("cp-plot")),
            ) {
                w.simulate_pointer(r.x + r.w * 0.6, r.y + r.h / 2.0);
                on_hover(r.w * 0.6);
                w.render_now();
            }
        });
        let later = if typed.is_some() { 4600 } else { 1600 };
        if let Some(symbol) = typed {
            crate::rt::set_timeout(1400, move || {
                let Some(w) = with(|s| s.window.clone()) else { return };
                if let Some(r) = w.rect_of("cp-symbol") {
                    w.simulate_pointer(r.x + r.w / 2.0, r.y + r.h / 2.0);
                    w.simulate_click();
                    for c in symbol.chars() {
                        w.simulate_char(c);
                    }
                    w.simulate_key(0x0D);
                }
            });
        }
        crate::rt::set_timeout(later, move || {
            if let Some(h) = window_hwnd()
                && let Err(error) = crate::snapshot::capture_window(h, std::path::Path::new(&path))
            {
                elog!("[capture] {error}");
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(index_at(0.0, 10), 0);
        assert_eq!(index_at(PLOT_W, 10), 9);
        assert_eq!(index_at(PLOT_W / 2.0, 3), 1);
        assert_eq!(index_at(-50.0, 10), 0);
        assert_eq!(index_at(5.0, 1), 0);
        assert_eq!(cumulative(&[1.0, 2.0, 3.0]), vec![1.0, 3.0, 6.0]);
        assert_eq!(pct(1.234), "+1,23%");
        assert_eq!(pct(-0.5), "−0,50%");
        assert_eq!(axis_text(0.0), "0");
        assert_eq!(axis_text(12_345.0), "12,3\u{a0}tys.");
        assert_eq!(axis_text(351.4), "351");
        assert_eq!(axis_text(5.781), "5,78");
        assert_eq!(axis_text(0.12345), "0,1235");
    }
}
