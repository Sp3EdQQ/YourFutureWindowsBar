//! Port of `src/widgets/builtin/ai/` (index.ts and shared.tsx): the AI usage widgets (Claude, Codex,
//! OpenCode, two providers side by side) and the pieces they share with providers2.

pub mod providers;
pub mod widgets;

use std::rc::Rc;

use crate::services::ai_usage::{
    AI_USAGE, LimitUsage, LocalUsage, ModelShare, UsageStatus, UsageWindow, hhmm, reset_label, short_weekday,
};
use crate::services::clock::local::local_time;
use crate::services::clock::{ClockSubscription, now_ms, on_clock};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, Justify, Style, TextAlign, row, text, view};
use crate::widgets::Ctx;
use crate::widgets::builtin::online::one_row;
use crate::widgets::ui::meter;

pub use widgets::definitions;

/// Below 34 px (the 40–44 px bar's 28 px tile) the AI tiles follow finance's oneRow: a title and its
/// value go on one row, and two meter rows tighten to 1.1 lines with no gap between them so both
/// fit; whatever is left out is in the tile's tip.
pub fn short() -> bool {
    one_row()
}

/// The line height of a meter-row text: tight on a short tile, the font's own above.
pub fn tight(s: Style) -> Style {
    if short() { s.line_height(1.1) } else { s }
}

/// The gap between two meter rows: none on a short tile.
pub fn row_gap(gap: f32) -> f32 {
    if short() { 0.0 } else { gap }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Claude,
    Codex,
    Opencode,
    Gemini,
    Copilot,
    OpenRouter,
    Antigravity,
    Cursor,
}

impl Brand {
    /// (colour, letter, name).
    pub fn mark(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Brand::Claude => ("#d97757", "C", "Claude"),
            Brand::Codex => ("#10a37f", "◎", "Codex"),
            Brand::Opencode => ("#3b3b40", "O", "OpenCode"),
            Brand::Gemini => ("#4285f4", "G", "Gemini"),
            Brand::Copilot => ("#24292f", "G", "GitHub Copilot"),
            Brand::OpenRouter => ("#6467f2", "R", "OpenRouter"),
            Brand::Antigravity => ("#3186ff", "A", "Antigravity"),
            Brand::Cursor => ("#2f2f33", "C", "Cursor"),
        }
    }
}

pub const AMBER: &str = ui::ORANGE;

/// Meter colour after how much of the window is gone.
pub fn tone(used: u32) -> &'static str {
    if used >= 90 {
        ui::DANGER
    } else if used >= 70 {
        AMBER
    } else {
        ui::GREEN
    }
}

/// The next moment a "resets in" label (reset_label) of these reset times changes: whole minutes
/// below a day ("2h 13min", "5min", "teraz"), the weekday and time above.
pub fn next_label_change(resets: impl IntoIterator<Item = f64>, now: f64) -> Option<f64> {
    resets
        .into_iter()
        .filter(|r| *r > now)
        .map(|r| {
            let minutes = ((r - now) / 60_000.0).ceil();
            r - (minutes.min(24.0 * 60.0) - 1.0) * 60_000.0
        })
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
}

/// Every reset time the AI usage store holds.
fn usage_resets() -> Vec<f64> {
    AI_USAGE.with(|u| {
        let u = u.get();
        let mut out = Vec::new();
        for l in [&u.claude, &u.codex] {
            out.extend(l.session.and_then(|w| w.resets_at));
            out.extend(l.weekly.and_then(|w| w.resets_at));
            out.extend(l.weekly_model.as_ref().and_then(|(w, _)| w.resets_at));
        }
        out
    })
}

/// A per-instance counter whose `tick` re-renders the countdowns exactly when a shown "resets in"
/// label changes (the shared clock, not a 30 s check). Each render calls `tick`, which re-plans the
/// wake for the reset times it now shows.
#[derive(Clone)]
pub struct Ticker {
    count: Store<u32>,
    sub: Rc<ClockSubscription>,
}

impl Ticker {
    pub fn tick(&self) -> u32 {
        self.sub.update();
        self.count.value()
    }
}

/// A ticker over the reset times `resets` returns.
pub fn ticker_with(ctx: &Ctx, resets: impl Fn() -> Vec<f64> + 'static) -> Ticker {
    let count = Store::new(0u32);
    let c = count.clone();
    let sub = Rc::new(on_clock(
        Rc::new(move |now, covered| {
            if covered {
                None
            } else {
                next_label_change(resets(), now)
            }
        }),
        move |_| c.update(|n| *n += 1),
    ));
    let s = sub.clone();
    ctx.on_dispose(move || s.cancel());
    Ticker { count, sub }
}

/// The ticker of the AI usage tiles.
pub fn ticker(ctx: &Ctx) -> Ticker {
    ticker_with(ctx, usage_resets)
}

/// A round brand mark with its letter.
pub fn logo(brand: Brand, size: Option<f32>) -> El {
    let (color, letter, _) = brand.mark();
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
        .child(text(letter).s(|s| {
            s.font_size(crate::util::js_round((size * 0.62) as f64))
                .weight(800)
                .fg("#fff")
        }))
}

/// Width of a meter row's label ("5h", "tydz.", "dzień").
const LABEL_W: f32 = 26.0;

/// "5h ▬▬▬── 37% 2h 13min"
pub fn limit_row(label: &str, window: Option<UsageWindow>, meter_w: Option<f32>, reset: bool) -> El {
    let used = window.map_or(0, |w| w.used);
    let reset = if reset {
        reset_label(window.and_then(|w| w.resets_at))
    } else {
        String::new()
    };
    let r = row()
        .s(|s| s.align(Align::Center).gap(6))
        .child(text(label.to_string()).s(|s| tight(s.font_size(10).weight(600).fg(ui::MUTED).w(LABEL_W))))
        .child(meter(
            used as f64 / 100.0,
            meter_w.unwrap_or(52.0),
            Some(tone(used)),
            None,
        ))
        .child(text(window.map_or("—".to_string(), |_| format!("{used}%"))).s(|s| {
            tight(
                s.font_size(11)
                    .weight(700)
                    .fg(if window.is_some() { ui::TEXT } else { ui::FAINT })
                    .tabular()
                    .w(30)
                    .text_align(TextAlign::End),
            )
        }));
    if reset.is_empty() {
        r
    } else {
        r.child(text(reset).s(|s| tight(s.font_size(10).fg(ui::MUTED).tabular())))
    }
}

/// The status of a usage source, for the line shown instead of the meters.
#[derive(Clone, Copy)]
pub struct StatusOf<'a> {
    pub status: UsageStatus,
    pub note: &'a str,
}

impl<'a> From<&'a LimitUsage> for StatusOf<'a> {
    fn from(u: &'a LimitUsage) -> Self {
        StatusOf {
            status: u.status,
            note: &u.note,
        }
    }
}

impl<'a> From<&'a LocalUsage> for StatusOf<'a> {
    fn from(u: &'a LocalUsage) -> Self {
        StatusOf {
            status: u.status,
            note: &u.note,
        }
    }
}

/// The line shown instead of the meters when there is nothing to draw ("nie zainstalowano",
/// "otwórz Claude Code").
pub fn status_line<'a>(u: impl Into<StatusOf<'a>>) -> El {
    let u = u.into();
    let t = if u.status == UsageStatus::Loading {
        "wczytywanie…".to_string()
    } else if !u.note.is_empty() {
        u.note.to_string()
    } else if u.status == UsageStatus::Error {
        "niedostępne".into()
    } else {
        String::new()
    };
    let color = if u.status == UsageStatus::Expired {
        AMBER
    } else {
        ui::MUTED
    };
    text(t).s(move |s| s.font_size(10).fg(color))
}

pub fn shows_data(status: UsageStatus) -> bool {
    status == UsageStatus::Ok
}

/// "dziś o 16:40", "jutro o 09:00", "ndz., 18.05 o 01:00".
pub fn when_label(ms: f64) -> String {
    when_label_at(ms, now_ms())
}

fn day_number(ms: f64) -> i64 {
    let t = local_time(ms);
    (crate::services::online_ical::utc_ms(t.wYear as i64, t.wMonth as i64, t.wDay as i64, 0, 0, 0) / 86_400_000.0)
        as i64
}

pub fn when_label_at(ms: f64, now: f64) -> String {
    let date = match day_number(ms) - day_number(now) {
        0 => "dziś".to_string(),
        1 => "jutro".into(),
        -1 => "wczoraj".into(),
        _ => {
            let t = local_time(ms);
            format!("{}., {:02}.{:02}", short_weekday(ms), t.wDay, t.wMonth)
        }
    };
    format!("{date} o {}", hhmm(ms))
}

/// "z 11:10" (today), "z pon 11:10": when a reading was taken, for the tile itself.
pub fn reading_label(ms: f64) -> String {
    reading_label_at(ms, now_ms())
}

fn reading_label_at(ms: f64, now: f64) -> String {
    if day_number(ms) == day_number(now) {
        format!("z {}", hhmm(ms))
    } else {
        format!("z {} {}", short_weekday(ms), hhmm(ms))
    }
}

/// The tip line saying how to get live numbers instead of the desktop app's last reading.
pub const FROM_APP_HINT: &str = "Na bieżąco i z czasem odnowienia po zalogowaniu Claude Code w terminalu (/login)";

/// "Sesja 5 h: wykorzystano 37%, odnowienie za 2h 12min (dziś o 16:40)".
pub fn window_line(label: &str, w: Option<UsageWindow>) -> String {
    let Some(w) = w else {
        return format!("{label}: brak danych");
    };
    let reset = match w.resets_at {
        Some(r) if r != 0.0 => format!(", odnowienie za {} ({})", reset_label(Some(r)), when_label(r)),
        _ => String::new(),
    };
    format!("{label}: wykorzystano {}%{reset}", w.used)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Session,
    Weekly,
    Model,
}

/// The tip of a plan-limit tile: each window with its reset, where the numbers come from and when
/// they were read, and what a click does.
pub fn limit_tip(
    name: &str,
    u: &LimitUsage,
    source: &str,
    preview: bool,
    click: Option<&str>,
    windows: &[Window],
) -> Vec<String> {
    let mut lines = vec![if u.plan.is_empty() {
        name.to_string()
    } else {
        format!("{name} (plan {})", u.plan)
    }];
    if u.status != UsageStatus::Ok {
        lines.push(if !u.note.is_empty() {
            u.note.clone()
        } else if u.status == UsageStatus::Loading {
            "Wczytywanie…".into()
        } else {
            "Niedostępne".into()
        });
    } else {
        if windows.contains(&Window::Session) {
            lines.push(window_line("Sesja 5 h", u.session));
        }
        if windows.contains(&Window::Weekly) && u.weekly.is_some() {
            lines.push(window_line("Limit tygodniowy", u.weekly));
        }
        if windows.contains(&Window::Model)
            && let Some((w, label)) = &u.weekly_model
        {
            lines.push(window_line(&format!("Tygodniowy limit {label}"), Some(*w)));
        }
        if u.from_app && !preview {
            lines.push(FROM_APP_HINT.into());
        }
    }
    lines.push(if preview {
        "Przykładowe dane".into()
    } else if u.from_app {
        format!("Źródło: aplikacja Claude, jej ostatni odczyt {}", when_label(u.updated))
    } else if u.updated != 0.0 {
        format!("Źródło: {source}, odczyt {}", when_label(u.updated))
    } else {
        format!("Źródło: {source}")
    });
    if let Some(c) = click {
        lines.push(c.to_string());
    }
    lines
}

pub const ALL_WINDOWS: [Window; 3] = [Window::Session, Window::Weekly, Window::Model];

fn in_hours(h: f64) -> f64 {
    now_ms() + h * 3_600_000.0
}

/// Sample data for the gallery.
pub mod demo {
    use super::*;

    fn window(used: u32, hours: f64) -> Option<UsageWindow> {
        Some(UsageWindow {
            used,
            resets_at: Some(in_hours(hours)),
        })
    }

    pub fn claude() -> LimitUsage {
        LimitUsage {
            status: UsageStatus::Ok,
            note: String::new(),
            plan: "Max".into(),
            session: window(37, 2.2),
            weekly: window(58, 76.0),
            weekly_model: window(64, 76.0).map(|w| (w, "Opus".to_string())),
            updated: now_ms(),
            from_app: false,
        }
    }

    pub fn codex() -> LimitUsage {
        LimitUsage {
            status: UsageStatus::Ok,
            note: String::new(),
            plan: "Plus".into(),
            session: window(73, 3.4),
            weekly: window(41, 98.0),
            weekly_model: None,
            updated: now_ms(),
            from_app: false,
        }
    }

    pub fn opencode() -> LocalUsage {
        LocalUsage {
            status: UsageStatus::Ok,
            note: String::new(),
            tokens_5h: 412_000.0,
            tokens_7d: 3_840_000.0,
            cost_5h: 0.84,
            cost_7d: 6.12,
            messages_7d: 643,
            top: vec![ModelShare {
                model: "deepseek-v4.1-flash".into(),
                share: 72,
            }],
            updated: now_ms(),
        }
    }

    pub fn claude_models() -> Vec<ModelShare> {
        vec![ModelShare {
            model: "Opus 4.5".into(),
            share: 81,
        }]
    }
}

/// "0,84 USD": a cost the tools record in dollars, written the Polish way.
pub fn usd(cost: f64) -> String {
    format!("{} USD", crate::services::hardware_perf::pl_number(cost, 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_changes() {
        let now = 1_000_000_000.0;
        let min = 60_000.0;
        // 2h 13min away (rounded up): the label changes when 2h 12min are left.
        let r = now + 132.5 * min;
        assert_eq!(next_label_change([r], now), Some(r - 132.0 * min));
        // More than a day away: it changes when exactly a day is left (to "23h 59min").
        let far = now + 3.0 * 1440.0 * min;
        assert_eq!(next_label_change([far, now - 1.0], now), Some(far - 1439.0 * min));
        assert_eq!(next_label_change([], now), None);
    }

    #[test]
    fn tips() {
        let u = demo::claude();
        let lines = limit_tip("Claude", &u, "API", false, Some("Kliknij"), &ALL_WINDOWS);
        assert_eq!(lines[0], "Claude (plan Max)");
        assert!(lines[1].starts_with("Sesja 5 h: wykorzystano 37%, odnowienie za 2h 12min ("));
        assert!(lines[2].starts_with("Limit tygodniowy: wykorzystano 58%"));
        assert!(lines[3].starts_with("Tygodniowy limit Opus: wykorzystano 64%"));
        assert!(lines[4].starts_with("Źródło: API, odczyt dziś o "));
        assert_eq!(lines[5], "Kliknij");
        let missing = LimitUsage {
            status: UsageStatus::Missing,
            note: "nie zainstalowano".into(),
            ..Default::default()
        };
        assert_eq!(
            limit_tip("Codex", &missing, "x", true, None, &[Window::Session]),
            ["Codex", "nie zainstalowano", "Przykładowe dane"]
        );
        assert_eq!(window_line("Sesja 5 h", None), "Sesja 5 h: brak danych");
        assert_eq!(usd(6.123), "6,12 USD");
        // The desktop app's last reading: no reset, its time and how to get live numbers.
        let at = now_ms() - 3_600_000.0;
        let app = LimitUsage {
            status: UsageStatus::Ok,
            session: Some(UsageWindow {
                used: 44,
                resets_at: None,
            }),
            weekly: Some(UsageWindow {
                used: 49,
                resets_at: None,
            }),
            updated: at,
            from_app: true,
            ..Default::default()
        };
        let lines = limit_tip("Claude", &app, "API", false, Some("Kliknij"), &ALL_WINDOWS);
        assert_eq!(
            lines,
            [
                "Claude".to_string(),
                "Sesja 5 h: wykorzystano 44%".into(),
                "Limit tygodniowy: wykorzystano 49%".into(),
                FROM_APP_HINT.into(),
                format!("Źródło: aplikacja Claude, jej ostatni odczyt {}", when_label(at)),
                "Kliknij".into(),
            ]
        );
    }

    #[test]
    fn reading_labels() {
        let now = now_ms();
        assert_eq!(reading_label_at(now, now), format!("z {}", hhmm(now)));
        let earlier = now - 3.0 * 86_400_000.0;
        assert_eq!(
            reading_label_at(earlier, now),
            format!("z {} {}", short_weekday(earlier), hhmm(earlier))
        );
    }

    #[test]
    fn when_labels() {
        let now = now_ms();
        assert_eq!(when_label_at(now, now), format!("dziś o {}", hhmm(now)));
        let day = 86_400_000.0;
        assert!(when_label_at(now + day, now).starts_with("jutro o "));
        assert!(when_label_at(now - day, now).starts_with("wczoraj o "));
        assert!(when_label_at(now + 4.0 * day, now).contains("., "));
    }
}
