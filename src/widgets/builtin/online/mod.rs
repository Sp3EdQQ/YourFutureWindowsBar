//! Port of `src/widgets/builtin/online/` (index.ts and common.tsx): the online widgets (GitHub,
//! Linear, Supabase, Resend, Plausible, Dub, LeetCode, the iCal calendar) and what they share. Each
//! reads an official API with the user's own key (or shows sample data without one) on a refresh
//! loop (`net::remote`: it rests while the dock is covered and backs off after failures).

pub mod calendar;
pub mod garmin;
pub mod github;
pub mod leetcode;
pub mod services;
#[cfg(test)]
mod shot;

use std::cell::RefCell;
use std::rc::Rc;

use crate::net::remote::{RefreshLoop, refresh_widget, reload_on_settings};
use crate::services::ai_usage::pl_decimal;
use crate::services::hardware_perf::pl_number;
use crate::theme::ui;
use crate::ui::{Align, El, Justify, row, text, view};
use crate::widgets::{Ctx, Definition};

/// The online widgets (the original's `online/index.ts`).
pub fn definitions() -> Vec<Definition> {
    let mut out = github::definitions();
    out.extend(services::definitions());
    out.push(leetcode::definition());
    out.push(calendar::definition());
    out.push(garmin::definition());
    out
}

// ---------------------------------------------------------------- refresh

/// A finished load: call it when the data (or the error) is in the state.
pub type Finish = Box<dyn FnOnce()>;

/// Each instance's "Odśwież teraz" (the original's `registerRefresh` / `refreshNow`).
#[derive(Clone, Default)]
pub struct Refresher(Rc<RefCell<Option<RefreshLoop>>>);

impl Refresher {
    pub fn now(&self) {
        if let Some(l) = self.0.borrow().as_ref() {
            l.now();
        }
    }
}

/// `refreshWidget(ctx, every, load, failed)`: `load` now and every `every_ms`, backing off while
/// `failed` says the last load failed. The returned handle runs it at once ("Odśwież teraz").
pub fn refresh(
    ctx: &Ctx,
    every_ms: u64,
    load: impl Fn(Finish) + 'static,
    failed: impl Fn() -> bool + 'static,
) -> Refresher {
    let load = Rc::new(load);
    let run: crate::net::remote::Run = Rc::new(move |done| load(Box::new(move || done(Ok(())))));
    let l = refresh_widget(ctx, Rc::new(move || every_ms), run, Some(Rc::new(failed)));
    // A token typed in the settings shows its data a second later, not at the next period.
    reload_on_settings(ctx, &l);
    let r = Refresher(Rc::new(RefCell::new(Some(l))));
    let slot = r.0.clone();
    ctx.on_dispose(move || drop(slot.borrow_mut().take()));
    r
}

/// The "Odśwież teraz" menu entry.
pub fn refresh_item(r: &Refresher) -> crate::menu::MenuItem {
    let r = r.clone();
    crate::menu::MenuItem::new("Odśwież teraz", move || r.now()).icon("download")
}

/// A continuation: called once with a result.
pub type Then<T> = Box<dyn FnOnce(T)>;

/// A callback-style task: it calls its continuation once with its result.
pub type Task<T> = Box<dyn FnOnce(Then<T>)>;

/// Runs the tasks at once and calls `done` with every result, in their order (`Promise.all` /
/// `allSettled` over callbacks, on the UI thread).
pub fn join_all<T: 'static>(tasks: Vec<Task<T>>, done: impl FnOnce(Vec<T>) + 'static) {
    let n = tasks.len();
    if n == 0 {
        return done(Vec::new());
    }
    let slots: Rc<RefCell<Vec<Option<T>>>> = Rc::new(RefCell::new((0..n).map(|_| None).collect()));
    let done: Rc<RefCell<Option<Then<Vec<T>>>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    for (i, task) in tasks.into_iter().enumerate() {
        let slots = slots.clone();
        let done = done.clone();
        task(Box::new(move |value| {
            slots.borrow_mut()[i] = Some(value);
            if slots.borrow().iter().all(Option::is_some) {
                let all = slots.borrow_mut().drain(..).flatten().collect();
                if let Some(f) = done.borrow_mut().take() {
                    f(all);
                }
            }
        }));
    }
}

// ---------------------------------------------------------------- formatting

/// The text of an error for a tile: at most 120 characters.
pub fn error_text(message: &str) -> String {
    if message.chars().count() > 120 {
        format!("{}…", message.chars().take(117).collect::<String>())
    } else {
        message.to_string()
    }
}

/// A compact pl-PL number (`Intl.NumberFormat("pl-PL", { notation: "compact", maximumFractionDigits: 1 })`):
/// "904", "1,3 tys.", "48,2 tys.", "1,5 mln", "2 mld".
pub fn compact(n: f64) -> String {
    const UNITS: [(f64, &str); 4] = [(1e12, "bln"), (1e9, "mld"), (1e6, "mln"), (1e3, "tys.")];
    let abs = n.abs();
    let mut unit = UNITS.iter().position(|(v, _)| abs >= *v);
    // 999 950 rounds up to 1000 tys.: the next unit.
    if let Some(i) = unit
        && i > 0
        && crate::util::js_round(abs / UNITS[i].0 * 10.0) / 10.0 >= 1000.0
    {
        unit = Some(i - 1);
    }
    if unit.is_none() && crate::util::js_round(abs * 10.0) / 10.0 >= 1000.0 {
        unit = Some(UNITS.len() - 1);
    }
    match unit {
        Some(i) => format!("{} {}", pl_decimal(n / UNITS[i].0, 1), UNITS[i].1),
        None => pl_decimal(n, 1),
    }
}

/// A whole number as pl-PL writes it ("1284", "48 210").
pub fn int(n: f64) -> String {
    pl_number(crate::util::js_round(n), 0)
}

/// `encodeURIComponent`.
pub fn uri_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The last lines of every online tip: where the numbers come from (or why they are samples) and
/// the click.
pub fn source_lines(demo: bool, error: &str, source: &str, click: &str, setup: Option<&str>) -> Vec<String> {
    let setup = setup.unwrap_or("podaj klucz w ustawieniach");
    vec![
        if demo {
            format!("Przykładowe dane: {setup}")
        } else if !error.is_empty() {
            format!("Nie udało się odczytać: {error}")
        } else {
            format!("Źródło: {source}")
        },
        click.to_string(),
    ]
}

/// "▲ 18%" for the tips.
pub fn change_line(change: f64) -> String {
    format!(
        "{} {}%",
        if change >= 0.0 { "▲" } else { "▼" },
        crate::util::js_round(change.abs())
    )
}

pub fn percent_change(current: f64, previous: f64) -> f64 {
    if previous != 0.0 {
        (current - previous) / previous.abs() * 100.0
    } else {
        0.0
    }
}

// ---------------------------------------------------------------- pieces

/// Brand mark: a coloured rounded square with a letter.
pub fn badge(color: &str, letter: &str, size: Option<f32>, fg: Option<&str>) -> El {
    let s = size.unwrap_or(16.0);
    let fg = fg.unwrap_or("#fff").to_string();
    view()
        .s(|st| {
            st.w(s)
                .h(s)
                .radius(s * 0.3)
                .bg(color)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
        })
        .child(text(letter.to_string()).s(move |st| {
            st.font_size(crate::util::js_round((s * 0.6) as f64))
                .weight(800)
                .fg(fg.as_str())
        }))
}

/// Title line with the "demo" / "błąd" tag on its baseline; the title clips before the value beside it.
pub fn title(text_: &str, demo: bool, error: &str) -> El {
    let tag = if !error.is_empty() {
        Some(text("błąd").s(|s| s.font_size(10).fg(ui::DANGER).shrink(0)))
    } else if demo {
        Some(text("demo").s(|s| s.font_size(10).fg(ui::FAINT).shrink(0)))
    } else {
        None
    };
    row()
        .s(|s| s.flex(1).align(Align::Center).gap(4).clip())
        .child(text(text_.to_string()).s(|s| {
            s.font_size(11)
                .weight(600)
                .fg(ui::TEXT)
                .shrink(1)
                .min_w(0)
                .clip()
                .ellipsis()
        }))
        .child(tag)
}

/// Small value + label pair on one baseline.
pub fn stat(label: &str, value: String, color: Option<&str>) -> El {
    let color = color.unwrap_or(ui::TEXT).to_string();
    row()
        .s(|s| s.align(Align::End).gap(3))
        .child(text(value).s(move |s| s.font_size(12).weight(700).fg(color.as_str())))
        .child(text(label.to_string()).s(|s| s.font_size(9).fg(ui::MUTED)))
}

/// Week-over-week arrow and percentage.
pub fn trend(change: f64) -> El {
    let up = change >= 0.0;
    text(change_line(change)).s(move |s| s.font_size(10).weight(700).fg(if up { ui::GREEN } else { ui::DANGER }))
}

/// Below 34 px (a 40–44 px bar) two rows do not fit a tile: the change goes beside the value and the
/// chart is left out (finance/shared's `oneRow`).
pub fn one_row() -> bool {
    ui::tile::height() < 34.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(compact(904.0), "904");
        assert_eq!(compact(1284.0), "1,3 tys.");
        assert_eq!(compact(48_210.0), "48,2 tys.");
        assert_eq!(compact(1_500_000.0), "1,5 mln");
        assert_eq!(compact(999_960.0), "1 mln");
        assert_eq!(compact(2e9), "2 mld");
        assert_eq!(int(48_210.0), "48\u{a0}210");
        assert_eq!(change_line(17.6), "▲ 18%");
        assert_eq!(change_line(-3.2), "▼ 3%");
        assert_eq!(percent_change(3605.0, 3055.0).round(), 18.0);
        assert_eq!(percent_change(5.0, 0.0), 0.0);
        assert_eq!(
            uri_encode("is:pr is:open author:ana"),
            "is%3Apr%20is%3Aopen%20author%3Aana"
        );
        assert_eq!(error_text(&"x".repeat(130)).chars().count(), 118);
    }

    #[test]
    fn joins_in_order() {
        let got = Rc::new(RefCell::new(Vec::new()));
        let g = got.clone();
        let later: Rc<RefCell<Option<Then<u32>>>> = Rc::new(RefCell::new(None));
        let l = later.clone();
        join_all(
            vec![
                Box::new(move |k: Box<dyn FnOnce(u32)>| *l.borrow_mut() = Some(k)) as Task<u32>,
                Box::new(|k: Box<dyn FnOnce(u32)>| k(2)),
            ],
            move |all| *g.borrow_mut() = all,
        );
        assert!(got.borrow().is_empty());
        let k = later.borrow_mut().take().unwrap();
        k(1);
        assert_eq!(*got.borrow(), [1, 2]);
    }
}
