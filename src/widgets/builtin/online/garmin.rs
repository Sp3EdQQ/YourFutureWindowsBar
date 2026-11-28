//! Garmin Connect: today's steps, Body Battery, sleep and the rest of the day from the user's own
//! Garmin account (`services::garmin`). The account is signed in from the widget's options; without
//! one the tile shows sample numbers, as the other online widgets do without a key.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::json;

use super::github::obj;
use super::{int, one_row, source_lines};
use crate::gallery::settings::button;
use crate::menu::MenuItem;
use crate::services::ai_usage::pl_decimal;
use crate::services::clock::local::local_time;
use crate::services::garmin::{self, Activity, CONNECT_URL, Day, Garmin, Phase, demo_day};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::controls::{InputOptions, input_with};
use crate::ui::{Align, El, column, label, row, text};
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Definition, Meta, Setting, define};

// ---------------------------------------------------------------- metrics

#[derive(Clone, Copy, Debug, PartialEq)]
enum Metric {
    Steps,
    Battery,
    Sleep,
    Readiness,
    HeartRate,
    Stress,
}

const METRICS: [Metric; 6] = [
    Metric::Steps,
    Metric::Battery,
    Metric::Sleep,
    Metric::Readiness,
    Metric::HeartRate,
    Metric::Stress,
];

impl Metric {
    fn key(self) -> &'static str {
        match self {
            Metric::Steps => "steps",
            Metric::Battery => "battery",
            Metric::Sleep => "sleep",
            Metric::Readiness => "readiness",
            Metric::HeartRate => "hr",
            Metric::Stress => "stress",
        }
    }

    fn of(key: &str) -> Metric {
        METRICS.into_iter().find(|m| m.key() == key).unwrap_or(Metric::Steps)
    }

    /// The config key of "show it beside the main number".
    fn toggle(self) -> &'static str {
        match self {
            Metric::Steps => "show_steps",
            Metric::Battery => "show_battery",
            Metric::Sleep => "show_sleep",
            Metric::Readiness => "show_readiness",
            Metric::HeartRate => "show_hr",
            Metric::Stress => "show_stress",
        }
    }

    /// Its short name beside a small number.
    fn short(self) -> &'static str {
        match self {
            Metric::Steps => "kroki",
            Metric::Battery => "BB",
            Metric::Sleep => "sen",
            Metric::Readiness => "TR",
            Metric::HeartRate => "HR",
            Metric::Stress => "stres",
        }
    }

    /// Its name under the main number.
    fn long(self) -> &'static str {
        match self {
            Metric::Steps => "kroków",
            Metric::Battery => "Body Battery",
            Metric::Sleep => "sen",
            Metric::Readiness => "gotowość",
            Metric::HeartRate => "tętno spocz.",
            Metric::Stress => "stres",
        }
    }

    /// The number (None: the watch has not measured it) and its colour.
    fn reading(self, d: &Day) -> (Option<String>, &'static str) {
        match self {
            Metric::Steps => (
                d.steps.map(int),
                if d.steps.zip(d.step_goal).is_some_and(|(s, g)| s >= g) {
                    ui::GREEN
                } else {
                    ui::TEXT
                },
            ),
            Metric::Battery => (d.battery.map(int), battery_color(d.battery)),
            // Small: the score when there is one, the hours otherwise; big: always the hours.
            Metric::Sleep => (d.sleep_s.map(clock), score_color(d.sleep_score)),
            Metric::Readiness => (d.readiness.map(int), score_color(d.readiness)),
            Metric::HeartRate => (d.resting_hr.map(int), "#ff375f"),
            Metric::Stress => (d.stress.map(int), stress_color(d.stress)),
        }
    }

    /// The number shown small beside the main one.
    fn small(self, d: &Day) -> (Option<String>, &'static str) {
        match self {
            Metric::Sleep if d.sleep_score.is_some() => (d.sleep_score.map(int), score_color(d.sleep_score)),
            Metric::Steps => (d.steps.map(super::compact), ui::TEXT),
            _ => self.reading(d),
        }
    }
}

fn battery_color(v: Option<f64>) -> &'static str {
    match v {
        Some(v) if v >= 50.0 => ui::GREEN,
        Some(v) if v > 25.0 => "#ffcc00",
        Some(_) => ui::DANGER,
        None => ui::FAINT,
    }
}

/// Sleep score and training readiness: Garmin's bands (80+ good, 60+ fair).
fn score_color(v: Option<f64>) -> &'static str {
    match v {
        Some(v) if v >= 80.0 => ui::GREEN,
        Some(v) if v >= 60.0 => "#64d2ff",
        Some(v) if v >= 40.0 => "#ffcc00",
        Some(_) => ui::ORANGE,
        None => ui::TEXT,
    }
}

/// Garmin's stress bands: rest, low, medium, high.
fn stress_color(v: Option<f64>) -> &'static str {
    match v {
        Some(v) if v <= 25.0 => "#64d2ff",
        Some(v) if v <= 50.0 => "#ffcc00",
        Some(v) if v <= 75.0 => ui::ORANGE,
        Some(_) => ui::DANGER,
        None => ui::TEXT,
    }
}

// ---------------------------------------------------------------- formatting

/// Seconds as "7:32".
fn clock(s: f64) -> String {
    let m = (s / 60.0).round() as i64;
    format!("{}:{:02}", m / 60, m % 60)
}

/// Seconds as "7 h 32 min" ("28 min" under an hour).
fn duration(s: f64) -> String {
    let m = (s / 60.0).round() as i64;
    if m >= 60 {
        format!("{} h {} min", m / 60, m % 60)
    } else {
        format!("{m} min")
    }
}

fn km(m: f64) -> String {
    format!("{} km", pl_decimal(m / 1000.0, 1))
}

fn readiness_word(level: &str) -> Option<&'static str> {
    Some(match level {
        "PRIME" => "najwyższa",
        "HIGH" => "wysoka",
        "MODERATE" => "umiarkowana",
        "LOW" => "niska",
        "POOR" => "słaba",
        _ => return None,
    })
}

fn hrv_word(status: &str) -> Option<&'static str> {
    Some(match status {
        "BALANCED" => "zrównoważona",
        "UNBALANCED" => "niezrównoważona",
        "LOW" => "niska",
        "POOR" => "słaba",
        _ => return None,
    })
}

fn activity_word(kind: &str) -> &'static str {
    match kind {
        "running" | "street_running" | "trail_running" => "Bieg",
        "treadmill_running" | "indoor_running" => "Bieżnia",
        "cycling" | "road_biking" | "mountain_biking" | "gravel_cycling" => "Rower",
        "indoor_cycling" | "virtual_ride" => "Rower stacjonarny",
        "walking" | "casual_walking" | "speed_walking" => "Spacer",
        "hiking" => "Wędrówka",
        "lap_swimming" | "open_water_swimming" | "swimming" => "Pływanie",
        "strength_training" => "Trening siłowy",
        "yoga" => "Joga",
        "cardio" | "indoor_cardio" => "Cardio",
        _ => "Aktywność",
    }
}

/// "dziś 07:12", "wczoraj 18:40" or "26.11 18:40", from Garmin's "2026-11-28 07:12:03".
fn when(start: &str, today: &str, yesterday: &str) -> String {
    let (date, time) = start.split_once([' ', 'T']).unwrap_or((start, ""));
    let hm: String = time.chars().take(5).collect();
    let day = if date == today {
        "dziś".to_string()
    } else if date == yesterday {
        "wczoraj".to_string()
    } else {
        let mut parts = date.split('-').skip(1);
        match (parts.next(), parts.next()) {
            (Some(m), Some(d)) => format!("{d}.{m}"),
            _ => date.to_string(),
        }
    };
    if hm.is_empty() { day } else { format!("{day} {hm}") }
}

fn ymd(ms: f64) -> String {
    let t = local_time(ms);
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

fn activity_line(a: &Activity, now: f64) -> String {
    let name = if a.name.trim().is_empty() {
        activity_word(&a.kind).to_string()
    } else {
        a.name.trim().to_string()
    };
    let mut parts = vec![name];
    if !a.start.is_empty() {
        parts.push(when(&a.start, &ymd(now), &ymd(now - 86_400_000.0)));
    }
    parts.extend(a.distance_m.map(km));
    parts.extend(a.duration_s.map(duration));
    parts.extend(a.kcal.map(|k| format!("{} kcal", int(k))));
    format!("Ostatnia aktywność: {}", parts.join(" · "))
}

/// The tip's lines about the day (none for what the watch did not measure).
fn day_lines(d: &Day, now: f64) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(steps) = d.steps {
        let mut line = format!("Kroki: {}", int(steps));
        if let Some(goal) = d.step_goal {
            line += &format!(" z {} ({}%)", int(goal), int(steps / goal * 100.0));
        }
        if let Some(m) = d.distance_m.filter(|m| *m > 0.0) {
            line += &format!(" · {}", km(m));
        }
        out.push(line);
    }
    if let Some(b) = d.battery {
        let mut line = format!("Body Battery: {}", int(b));
        if let (Some(lo), Some(hi)) = (d.battery_low, d.battery_high) {
            line += &format!(" (dziś {}–{})", int(lo), int(hi));
        }
        out.push(line);
    }
    if let Some(s) = d.sleep_s {
        let mut line = format!("Sen: {}", duration(s));
        if let Some(score) = d.sleep_score {
            line += &format!(" · ocena {}", int(score));
        }
        out.push(line);
    }
    let mut body = Vec::new();
    body.extend(d.resting_hr.map(|hr| format!("Tętno spoczynkowe: {}/min", int(hr))));
    body.extend(d.stress.map(|s| format!("stres: {}", int(s))));
    if !body.is_empty() {
        out.push(body.join(" · "));
    }
    let mut ready = Vec::new();
    if let Some(r) = d.readiness {
        ready.push(match readiness_word(&d.readiness_level) {
            Some(w) => format!("Gotowość treningowa: {} ({w})", int(r)),
            None => format!("Gotowość treningowa: {}", int(r)),
        });
    }
    if let Some(h) = d.hrv {
        ready.push(match hrv_word(&d.hrv_status) {
            Some(w) => format!("HRV: {} ms ({w})", int(h)),
            None => format!("HRV: {} ms", int(h)),
        });
    }
    if !ready.is_empty() {
        out.push(ready.join(" · "));
    }
    let mut more = Vec::new();
    more.extend(d.active_kcal.map(|k| format!("Aktywne kalorie: {} kcal", int(k))));
    more.extend(
        d.intensity_min
            .filter(|m| *m > 0.0)
            .map(|m| format!("minuty intensywne: {}", int(m))),
    );
    more.extend(d.floors.filter(|f| *f > 0.0).map(|f| format!("piętra: {}", int(f))));
    if !more.is_empty() {
        out.push(more.join(" · "));
    }
    out.extend(d.activity.as_ref().map(|a| activity_line(a, now)));
    out
}

/// The day to draw and whether it is the sample.
fn shown(g: &Garmin) -> (Day, bool) {
    match (&g.phase, &g.day) {
        (Phase::SignedIn, Some(d)) => (d.clone(), false),
        (Phase::SignedIn, None) => (Day::default(), false),
        _ => (demo_day(), true),
    }
}

fn tip_lines(g: &Garmin, now: f64) -> Vec<String> {
    let (day, demo) = shown(g);
    let mut lines = vec![if g.account.is_empty() || demo {
        "Garmin Connect".to_string()
    } else {
        format!("Garmin Connect · {}", g.account)
    }];
    lines.extend(day_lines(&day, now));
    if !demo && g.day.is_none() && g.error.is_empty() {
        lines.push("Wczytywanie…".into());
    }
    let read_at = if g.updated_ms > 0.0 {
        let t = local_time(g.updated_ms);
        format!("Garmin Connect, odczyt {:02}:{:02}", t.wHour, t.wMinute)
    } else {
        "Garmin Connect".into()
    };
    lines.extend(source_lines(
        demo,
        &g.error,
        &read_at,
        "Kliknij, aby otworzyć Garmin Connect",
        Some("zaloguj się w ustawieniach widżetu"),
    ));
    lines
}

// ---------------------------------------------------------------- the sign-in form

#[derive(Default)]
struct Draft {
    email: String,
    password: String,
    code: String,
}

thread_local! {
    /// What is typed into the sign-in form, in memory only (the password goes to Garmin and is
    /// dropped).
    static DRAFT: RefCell<Draft> = RefCell::new(Draft::default());
}

fn field(id: &str, value: String, placeholder: &str, secret: bool, submit: fn(), set: fn(&mut Draft, String)) -> El {
    input_with(
        id,
        &value,
        placeholder,
        InputOptions {
            secret,
            on_submit: Some(Rc::new(move |_| submit())),
            ..InputOptions::default()
        },
        move |v| {
            DRAFT.with(|d| set(&mut d.borrow_mut(), v));
            crate::ui::window::invalidate_all();
        },
    )
}

fn sign_in() {
    let (email, password) = DRAFT.with(|d| {
        let mut d = d.borrow_mut();
        (d.email.trim().to_string(), std::mem::take(&mut d.password))
    });
    garmin::sign_in_with(email, password);
    crate::ui::window::invalidate_all();
}

fn submit_code() {
    let code = DRAFT.with(|d| std::mem::take(&mut d.borrow_mut().code));
    garmin::submit_code(code);
    crate::ui::window::invalidate_all();
}

fn note(s: &str) -> El {
    label(s.to_string(), 11, ui::MUTED)
}

fn error_line(e: &str) -> Option<El> {
    (!e.is_empty()).then(|| label(e.to_string(), 11, ui::DANGER))
}

/// The account part of the options: signed in (with "Wyloguj"), the form, or the code Garmin sent.
fn account_form() -> El {
    let g = garmin::garmin().get().clone();
    let draft = DRAFT.with(|d| {
        let d = d.borrow();
        (d.email.clone(), d.password.clone(), d.code.clone())
    });
    match g.phase {
        Phase::SignedIn => column()
            .s(|s| s.gap(8))
            .child(
                row()
                    .s(|s| s.gap(8).align(Align::Center))
                    .child(
                        label(
                            format!(
                                "Zalogowano: {}",
                                if g.account.is_empty() {
                                    "konto Garmin"
                                } else {
                                    &g.account
                                }
                            ),
                            12,
                            ui::GREEN,
                        )
                        .s(|s| s.flex(1).min_w(0).clip().ellipsis()),
                    )
                    .child(button("Wyloguj", true, || {
                        garmin::sign_out();
                        crate::ui::window::invalidate_all();
                    })),
            )
            .child(note(
                "Dok trzyma tylko tokeny Garmin Connect, zaszyfrowane dla tego użytkownika Windows (DPAPI). \
                 Hasło nie jest zapisywane.",
            )),
        Phase::SigningIn => note("Logowanie do Garmin… (to trwa kilka sekund)"),
        Phase::Verifying => note("Sprawdzanie kodu…"),
        Phase::Mfa { method } => {
            let how = match method.to_ascii_lowercase().as_str() {
                "email" => "e-mailem",
                "sms" | "phone" => "SMS-em",
                _ => "w aplikacji uwierzytelniającej",
            };
            column()
                .s(|s| s.gap(8))
                .child(label(
                    format!("Garmin wysłał kod weryfikacyjny {how}. Wpisz go tutaj:"),
                    12,
                    ui::TEXT,
                ))
                .child(
                    row()
                        .s(|s| s.gap(8).align(Align::Center))
                        .child(column().s(|s| s.flex(1).min_w(0)).child(field(
                            "garmin-code",
                            draft.2,
                            "123456",
                            false,
                            submit_code,
                            |d, v| d.code = v,
                        )))
                        .child(button("Potwierdź", false, submit_code))
                        .child(button("Anuluj", true, || {
                            garmin::sign_out();
                            crate::ui::window::invalidate_all();
                        })),
                )
                .child(error_line(&g.login_error))
        }
        Phase::SignedOut => column()
            .s(|s| s.gap(8))
            .child(field(
                "garmin-email",
                draft.0,
                "e-mail konta Garmin",
                false,
                sign_in,
                |d, v| d.email = v,
            ))
            .child(
                row()
                    .s(|s| s.gap(8).align(Align::Center))
                    .child(column().s(|s| s.flex(1).min_w(0)).child(field(
                        "garmin-password",
                        draft.1,
                        "hasło",
                        true,
                        sign_in,
                        |d, v| d.password = v,
                    )))
                    .child(button("Zaloguj", false, sign_in)),
            )
            .child(error_line(&g.login_error))
            .child(note(
                "Garmin nie ma API dla osób prywatnych: dok loguje się tak jak aplikacja Garmin Connect. \
                 Hasło trafia tylko do Garmin; zapisywane są wyłącznie tokeny, zaszyfrowane (DPAPI).",
            )),
    }
}

// ---------------------------------------------------------------- the tile

fn chip(m: Metric, d: &Day) -> El {
    let (value, color) = m.small(d);
    let color = if value.is_some() { color } else { ui::FAINT };
    row()
        .s(|s| s.align(Align::End).gap(2).shrink(0))
        .child(text(value.unwrap_or_else(|| "–".into())).s(move |s| s.font_size(10).weight(700).fg(color).tabular()))
        .child(text(m.short()).s(|s| s.font_size(9).fg(ui::MUTED)))
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "online-garmin",
            name: "Garmin",
            description: "Kroki, Body Battery, sen, tętno, stres i gotowość treningowa z Twojego konta Garmin Connect.",
            category: Category::Productivity,
        },
        |ctx| {
            if !ctx.is_preview() {
                ctx.hold(garmin::poller());
            }
        },
        |_: &(), ctx, preview| {
            let g = garmin::garmin().get().clone();
            let (day, demo) = shown(&g);
            let main = Metric::of(&ctx.get_str("main"));
            let (value, color) = main.reading(&day);
            let value = value.unwrap_or_else(|| "–".into());
            let mut sub = main.long().to_string();
            if main == Metric::Steps
                && let (Some(s), Some(goal)) = (day.steps, day.step_goal)
            {
                sub += &format!(" · {}%", int(s / goal * 100.0));
            }
            if main == Metric::Sleep
                && let Some(score) = day.sleep_score
            {
                sub += &format!(" · {}", int(score));
            }
            let failed = !g.error.is_empty() && !demo;
            if failed {
                sub = "błąd".into();
            } else if demo {
                sub += " · demo";
            }
            let sub_color = if failed { ui::DANGER } else { ui::MUTED };
            let chips: Vec<El> = METRICS
                .into_iter()
                .filter(|m| *m != main && ctx.get_bool(m.toggle()))
                .map(|m| chip(m, &day))
                .collect();
            let n = chips.len() as f32;
            let tip_state = garmin::garmin();
            let headline = row()
                .s(|s| s.align(Align::End).gap(4).shrink(0))
                .child(text(value.clone()).s(move |s| s.font_size(12).weight(700).fg(color).tabular()))
                .child(text(sub).s(move |s| s.font_size(9).fg(sub_color)));
            let chips = row().s(|s| s.align(Align::End).gap(6)).children(chips);
            let (body, width) = if one_row() {
                (
                    row()
                        .s(|s| s.flex(1).align(Align::Center).gap(8))
                        .child(headline)
                        .child(chips),
                    (120.0 + 44.0 * n).min(320.0),
                )
            } else {
                (
                    column().s(|s| s.flex(1).gap(1)).child(headline).child(chips),
                    (52.0 + 44.0 * n).clamp(150.0, 300.0),
                )
            };
            Tile::new()
                .icon(brand_icon("garmin", None))
                .value(value, Some(color))
                .width(width)
                .on_click(|| launch(CONNECT_URL))
                .tip(&format!("tip:{}", ctx.instance_id()), move || {
                    tip_lines(&tip_state.get(), crate::services::clock::now_ms())
                })
                .preview(preview)
                .child(brand_icon("garmin", Some(18.0)))
                .child(body)
                .build()
        },
    )
    .config(|| {
        obj(json!({
            "main": "steps",
            "show_steps": false,
            "show_battery": true,
            "show_sleep": true,
            "show_readiness": false,
            "show_hr": true,
            "show_stress": false,
        }))
    })
    .settings(vec![
        Setting::custom("account", "Konto Garmin Connect", account_form)
            .describe("Bez konta widżet pokazuje przykładowe dane. Konto jest jedno dla wszystkich widżetów Garmin."),
        Setting::choice(
            "main",
            "Główna liczba",
            &[
                ("steps", "Kroki"),
                ("battery", "Body Battery"),
                ("sleep", "Sen"),
                ("readiness", "Gotowość"),
                ("hr", "Tętno"),
                ("stress", "Stres"),
            ],
        ),
        Setting::toggle("show_steps", "Obok: kroki").when(|c| c.get("main").and_then(|v| v.as_str()) != Some("steps")),
        Setting::toggle("show_battery", "Obok: Body Battery")
            .when(|c| c.get("main").and_then(|v| v.as_str()) != Some("battery")),
        Setting::toggle("show_sleep", "Obok: ocena snu")
            .when(|c| c.get("main").and_then(|v| v.as_str()) != Some("sleep")),
        Setting::toggle("show_readiness", "Obok: gotowość treningowa")
            .when(|c| c.get("main").and_then(|v| v.as_str()) != Some("readiness")),
        Setting::toggle("show_hr", "Obok: tętno spoczynkowe")
            .when(|c| c.get("main").and_then(|v| v.as_str()) != Some("hr")),
        Setting::toggle("show_stress", "Obok: stres")
            .when(|c| c.get("main").and_then(|v| v.as_str()) != Some("stress")),
    ])
    .menu(|_: &(), _| {
        let signed_in = garmin::garmin().with(|g| g.phase == Phase::SignedIn);
        let mut items = vec![MenuItem::new("Otwórz Garmin Connect", || launch(CONNECT_URL)).icon("external-link")];
        if signed_in {
            items.push(MenuItem::new("Odśwież teraz", garmin::refresh_now).icon("download"));
        }
        vec![items]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_words() {
        assert_eq!(clock(27_120.0), "7:32");
        assert_eq!(duration(27_120.0), "7 h 32 min");
        assert_eq!(duration(1694.0), "28 min");
        assert_eq!(km(5210.3), "5,2 km");
        assert_eq!(when("2026-11-28 07:12:03", "2026-11-28", "2026-11-27"), "dziś 07:12");
        assert_eq!(when("2026-11-27 18:40:00", "2026-11-28", "2026-11-27"), "wczoraj 18:40");
        assert_eq!(when("2026-11-26 18:40:00", "2026-11-28", "2026-11-27"), "26.11 18:40");
        assert_eq!(Metric::of("hr"), Metric::HeartRate);
        assert_eq!(Metric::of("nope"), Metric::Steps);
    }

    #[test]
    fn tip_of_the_sample() {
        let lines = tip_lines(&Garmin::default(), 0.0);
        assert_eq!(lines[0], "Garmin Connect");
        // pl-PL groups only from five digits on.
        assert_eq!(lines[1], "Kroki: 8412 z 10\u{a0}000 (84%) · 6,2 km");
        assert_eq!(lines[2], "Body Battery: 72 (dziś 18–95)");
        assert_eq!(lines[3], "Sen: 7 h 32 min · ocena 84");
        assert_eq!(lines[4], "Tętno spoczynkowe: 52/min · stres: 28");
        assert_eq!(
            lines[5],
            "Gotowość treningowa: 65 (umiarkowana) · HRV: 48 ms (zrównoważona)"
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "Przykładowe dane: zaloguj się w ustawieniach widżetu")
        );
        let signed_in = Garmin {
            phase: Phase::SignedIn,
            error: "Garmin Connect: HTTP 500".into(),
            ..Garmin::default()
        };
        let lines = tip_lines(&signed_in, 0.0);
        assert!(
            lines
                .iter()
                .any(|l| l == "Nie udało się odczytać: Garmin Connect: HTTP 500")
        );
    }
}
