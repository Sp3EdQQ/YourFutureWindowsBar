//! Port of `src/widgets/builtin/online/calendar.tsx`: the next event and how soon it starts, from
//! one or more secret iCal links. A click opens the Calendar app.

use std::rc::Rc;

use serde_json::json;

use super::github::obj;
use super::{Finish, Refresher, Task, error_text, join_all, refresh, refresh_item};
use crate::config::on_config_saved;
use crate::menu::MenuItem;
use crate::net::remote::remote_get;
use crate::rt;
use crate::services::ai_usage::hhmm;
use crate::services::clock::local::{from_local, local_time};
use crate::services::clock::{ClockSubscription, ClockUnit, next_boundary, now_ms, on_clock};
use crate::services::online_ical::{CalendarEvent, parse_ics};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{column, text};
use crate::widgets::ui::{Tile, day_mark, dot};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const DAY: f64 = 86_400_000.0;

/// Local midnight of the day of `t`.
fn start_of_day(t: f64) -> f64 {
    let mut s = local_time(t);
    s.wHour = 0;
    s.wMinute = 0;
    s.wSecond = 0;
    s.wMilliseconds = 0;
    from_local(&s)
}

const WEEKDAYS: [&str; 7] = ["ndz", "pon", "wt", "śr", "czw", "pt", "sob"];

/// "teraz", "za 25 min", "za 2 h 10", "jutro 09:00", "śr 14:30".
pub fn how_soon(event: &CalendarEvent, now: f64) -> String {
    if event.start <= now {
        return if event.all_day {
            "dziś".into()
        } else {
            format!("teraz · do {}", hhmm(event.end))
        };
    }
    let mins = crate::util::js_round((event.start - now) / 60_000.0) as i64;
    let days = crate::util::js_round((start_of_day(event.start) - start_of_day(now)) / DAY) as i64;
    let t = local_time(event.start);
    let wd = WEEKDAYS[t.wDayOfWeek as usize % 7];
    if event.all_day {
        return if days == 1 {
            "jutro".into()
        } else {
            format!("{wd} {}", t.wDay)
        };
    }
    if mins < 60 {
        return format!("za {} min", mins.max(1));
    }
    if days == 0 {
        return if mins < 180 {
            format!("za {} h {:02}", mins / 60, mins % 60)
        } else {
            format!("dziś {}", hhmm(event.start))
        };
    }
    if days == 1 {
        return format!("jutro {}", hhmm(event.start));
    }
    format!("{wd} {}", hhmm(event.start))
}

fn demo_events() -> Vec<CalendarEvent> {
    let now = now_ms();
    let at = |mins_from_now: f64, length: f64, title: &str| {
        let start = crate::util::js_round((now + mins_from_now * 60_000.0) / 300_000.0) * 300_000.0;
        CalendarEvent {
            uid: title.into(),
            title: title.into(),
            location: String::new(),
            start,
            end: start + length * 60_000.0,
            all_day: false,
        }
    };
    vec![
        at(25.0, 30.0, "Daily zespołu"),
        at(150.0, 60.0, "Przegląd projektu"),
        at(60.0 * 22.0, 45.0, "1:1 z przełożoną"),
    ]
}

/// The http(s) links of the setting (webcal:// read as https://).
fn urls_of(value: &str) -> Vec<String> {
    value
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| {
            let lower = u.to_ascii_lowercase();
            for scheme in ["webcals://", "webcal://"] {
                if lower.starts_with(scheme) {
                    return format!("https://{}", &u[scheme.len()..]);
                }
            }
            u.to_string()
        })
        .filter(|u| {
            let l = u.to_ascii_lowercase();
            l.starts_with("http://") || l.starts_with("https://")
        })
        .collect()
}

#[derive(Clone, PartialEq)]
struct Agenda {
    events: Vec<CalendarEvent>,
    demo: bool,
    error: String,
}

struct State {
    data: Store<Agenda>,
    /// The moment the tile shows, moved on the shared clock when its text changes.
    time: Store<f64>,
    refresh: Refresher,
}

fn shown(e: &CalendarEvent, now: f64, all_day: bool) -> bool {
    e.end > now && (all_day || !e.all_day)
}

fn line_of(e: &CalendarEvent) -> String {
    format!(
        "{} · {}{}",
        if e.all_day {
            "Cały dzień".to_string()
        } else {
            hhmm(e.start)
        },
        e.title,
        if e.location.is_empty() {
            String::new()
        } else {
            format!(" ({})", e.location)
        }
    )
}

fn open_calendar() {
    launch("outlookcal:");
}

/// Reads every link (at once) and keeps what came back; an error shows only when nothing did.
fn load(ctx: &Ctx, data: &Store<Agenda>, finish: Finish) {
    let urls = urls_of(&ctx.get_str("urls"));
    if urls.is_empty() {
        data.set(Agenda {
            events: demo_events(),
            demo: true,
            error: String::new(),
        });
        return finish();
    }
    let from = start_of_day(now_ms());
    let to = from + 8.0 * DAY;
    let tasks: Vec<Task<Result<Vec<CalendarEvent>, String>>> = urls
        .into_iter()
        .map(|url| {
            Box::new(move |k: Box<dyn FnOnce(Result<Vec<CalendarEvent>, String>)>| {
                remote_get(&url, &[("Accept", "text/calendar")], "iCal", move |r| match r {
                    Err(e) => k(Err(e.message)),
                    Ok(res) if !res.ok() => k(Err(format!("iCal {}", res.status))),
                    // Long feeds take a moment to expand: parsed on a worker.
                    Ok(res) => rt::spawn(move || parse_ics(&res.text, from, to), move |events| k(Ok(events))),
                })
            }) as Task<_>
        })
        .collect();
    let data = data.clone();
    join_all(tasks, move |results| {
        let failed = results.iter().find_map(|r| r.as_ref().err()).cloned();
        let mut events: Vec<CalendarEvent> = results.into_iter().filter_map(Result::ok).flatten().collect();
        match failed {
            Some(e) if events.is_empty() => data.update(|s| s.error = error_text(&e)),
            failed => {
                events.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
                data.set(Agenda {
                    events,
                    demo: false,
                    error: failed.map(|e| error_text(&e)).unwrap_or_default(),
                });
            }
        }
        finish();
    });
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "online-calendar",
            name: "Kalendarz (iCal)",
            description: "Najbliższe wydarzenie i za ile się zaczyna, z jednego lub kilku tajnych linków iCal. Kliknięcie otwiera Kalendarz.",
            category: Category::Productivity,
        },
        |ctx| {
            let data = Store::new(Agenda {
                events: demo_events(),
                demo: true,
                error: String::new(),
            });
            let time = Store::new(now_ms());
            // The line under the title (how_soon) moves on the shared clock only when its text
            // changes: the rounded minutes ("za 25 min", "za 2 h 10"), the 15 min "soon" colour, the
            // start ("teraz"), the end (next event) and midnight ("jutro" -> today), not on a 30 s check.
            let (d, c) = (data.clone(), ctx.clone());
            let t = time.clone();
            let clock: Rc<ClockSubscription> = Rc::new(on_clock(
                Rc::new(move |now, covered| {
                    if covered {
                        return None;
                    }
                    let mut next = next_boundary(ClockUnit::Day, now);
                    let mut at = |t: f64| {
                        if t > now && t < next {
                            next = t;
                        }
                    };
                    let all_day = c.get_bool("showAllDay");
                    if let Some(e) = d.get().events.iter().find(|e| shown(e, now, all_day)) {
                        at(e.end);
                        if !e.all_day && e.start > now {
                            at(e.start);
                            at(e.start - 15.0 * 60_000.0);
                            let mins = crate::util::js_round((e.start - now) / 60_000.0);
                            at(e.start - (mins.min(180.0) - 0.5) * 60_000.0);
                        }
                    }
                    Some(next)
                }),
                move |now| t.set(now),
            ));
            // New events or settings re-plan the wake for what the tile now shows.
            let (d, c, k) = (data.clone(), ctx.clone(), clock.clone());
            let loader = move |finish: Finish| {
                let k = k.clone();
                load(
                    &c,
                    &d,
                    Box::new(move || {
                        k.update();
                        finish();
                    }),
                )
            };
            let f = data.clone();
            let refresh = refresh(ctx, 15 * 60_000, loader, move || !f.get().error.is_empty());
            let k = clock.clone();
            ctx.hold(on_config_saved(move || k.update()));
            ctx.on_dispose(move || clock.cancel());
            State { data, time, refresh }
        },
        |state: &State, ctx, preview| {
            let now = state.time.value();
            let s = state.data.get().clone();
            let all_day = ctx.get_bool("showAllDay");
            let next = s.events.iter().find(|e| shown(e, now, all_day)).cloned();
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let upcoming: Vec<String> = s
                    .events
                    .iter()
                    .filter(|e| shown(e, now, all_day))
                    .take(4)
                    .map(line_of)
                    .collect();
                let mut lines = if upcoming.is_empty() {
                    vec!["Brak wydarzeń w ciągu najbliższych 7 dni".to_string()]
                } else {
                    upcoming
                };
                lines.push(if s.demo {
                    "Przykładowe dane: podaj adres iCal w ustawieniach".into()
                } else if !s.error.is_empty() {
                    format!("Nie udało się odczytać: {}", s.error)
                } else {
                    "Źródło: Twoje kalendarze iCal".into()
                });
                lines.push("Kliknij, aby otworzyć Kalendarz".into());
                lines
            };
            let l = ui::tile::lines();
            let soon = next
                .as_ref()
                .is_some_and(|n| !n.all_day && n.start - now < 15.0 * 60_000.0);
            let dot_color = if !s.error.is_empty() {
                ui::DANGER
            } else if soon {
                ui::ORANGE
            } else {
                ui::BLUE
            };
            let title = next.as_ref().map_or("Brak wydarzeń".to_string(), |n| n.title.clone());
            let sub = format!(
                "{}{}",
                next.as_ref().map_or("w ciągu najbliższych 7 dni".to_string(), |n| how_soon(n, now)),
                if s.demo {
                    " · demo"
                } else if !s.error.is_empty() {
                    " · błąd"
                } else {
                    ""
                }
            );
            Tile::new()
                .icon(day_mark(now))
                .width(184)
                .on_click(open_calendar)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(dot(dot_color, Some(8.0), None))
                .child(
                    column()
                        .s(|st| st.flex(1).gap(l.gap))
                        .child(text(title).s(|st| {
                            st.font_size(l.primary)
                                .weight(600)
                                .fg(ui::TEXT)
                                .nowrap()
                                .clip()
                                .ellipsis()
                                .line_height(l.line_height)
                        }))
                        .child(text(sub).s(|st| {
                            st.font_size(l.secondary - 1.0)
                                .fg(if soon { ui::ORANGE } else { ui::MUTED })
                                .nowrap()
                                .clip()
                                .ellipsis()
                                .line_height(l.line_height)
                        })),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "urls": "", "showAllDay": false })))
    .settings(vec![
        Setting::text(
            "urls",
            "Tajne linki iCal",
            "https://calendar.google.com/calendar/ical/…/basic.ics",
            true,
        )
        .describe(
            "Jeden lub kilka adresów .ics (Google: tajny adres w formacie iCal; Outlook: opublikuj kalendarz → ICS), oddzielonych spacją lub przecinkiem. Puste pokazuje przykładowe dane.",
        ),
        Setting::toggle("showAllDay", "Pokazuj wydarzenia całodniowe jako najbliższe"),
    ])
    .menu(|state: &State, _| {
        let today = start_of_day(now_ms());
        let todays: Vec<MenuItem> = state
            .data
            .get()
            .events
            .iter()
            .filter(|e| e.start < today + DAY && e.end > today)
            .map(|e| MenuItem::new(&line_of(e), open_calendar))
            .collect();
        vec![
            if todays.is_empty() {
                vec![MenuItem::new("Brak wydarzeń dzisiaj", || {})]
            } else {
                todays
            },
            vec![
                MenuItem::new("Otwórz Kalendarz", open_calendar).icon("chevron-right"),
                refresh_item(&state.refresh),
            ],
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(start: f64, end: f64, all_day: bool) -> CalendarEvent {
        CalendarEvent {
            uid: "x".into(),
            title: "x".into(),
            location: String::new(),
            start,
            end,
            all_day,
        }
    }

    #[test]
    fn links() {
        assert_eq!(
            urls_of("webcal://a.example/x.ics, https://b.example/y.ics;ftp://c  WEBCALS://d.example/z"),
            [
                "https://a.example/x.ics",
                "https://b.example/y.ics",
                "https://d.example/z"
            ]
        );
        assert!(urls_of("").is_empty());
    }

    #[test]
    fn soon_labels() {
        // 10:00 local today.
        let mut t = local_time(now_ms());
        (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = (10, 0, 0, 0);
        let now = from_local(&t);
        let min = 60_000.0;
        assert_eq!(
            how_soon(&event(now - min, now + 30.0 * min, false), now),
            format!("teraz · do {}", hhmm(now + 30.0 * min))
        );
        assert_eq!(
            how_soon(&event(now + 25.0 * min, now + 55.0 * min, false), now),
            "za 25 min"
        );
        assert_eq!(
            how_soon(&event(now + 130.0 * min, now + 190.0 * min, false), now),
            "za 2 h 10"
        );
        assert_eq!(
            how_soon(&event(now + 300.0 * min, now + 330.0 * min, false), now),
            "dziś 15:00"
        );
        let tomorrow = now + DAY;
        assert_eq!(
            how_soon(&event(tomorrow - min * 60.0, tomorrow, false), now),
            "jutro 09:00"
        );
        assert_eq!(
            how_soon(&event(start_of_day(tomorrow), start_of_day(tomorrow) + DAY, true), now),
            "jutro"
        );
        assert_eq!(
            how_soon(&event(start_of_day(now), start_of_day(now) + DAY, true), now),
            "dziś"
        );
        let later = now + 3.0 * DAY;
        assert!(how_soon(&event(later, later + min, false), now).ends_with(" 10:00"));
    }
}
