//! Port of `src/widgets/builtin/online/github.tsx`: GitHub's unread notifications, an overview
//! (notifications, open PRs, stars) and the contribution grid with the current streak.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Map, Value, json};

use super::{
    Finish, Refresher, Task, badge, compact, error_text, int, join_all, refresh, refresh_item, source_lines, stat,
    title, uri_encode,
};
use crate::menu::MenuItem;
use crate::net::http::graphql;
use crate::net::remote::{next_link_of, remote_json};
use crate::rt;
use crate::services::clock::now_ms;
use crate::services::online_ical::{utc_day, utc_fields, utc_ms};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, Sides, column, row, text, view};
use crate::util::plural_pl;
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::{Tile, compact_view, compact_width};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const API: &str = "https://api.github.com";

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("Bearer {token}")),
        ("Accept".into(), "application/vnd.github+json".into()),
        ("X-GitHub-Api-Version".into(), "2022-11-28".into()),
    ]
}

fn token_setting() -> Setting {
    Setting::text("token", "Token GitHub", "ghp_… lub github_pat_…", true).describe(
        "Personal access token (klasyczny z zakresem notifications/repo albo fine-grained). Pusty pokazuje przykładowe dane.",
    )
}

fn token_config() -> Map<String, Value> {
    obj(json!({ "token": "" }))
}

pub(super) fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// A GET through the remote cache with owned headers.
fn get(url: &str, h: &[(String, String)], done: impl FnOnce(Result<(Value, Option<String>), String>) + 'static) {
    let refs: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    remote_json(url, &refs, "GitHub", move |r| {
        done(r.map(|(body, res)| (body, next_link_of(&res))).map_err(|e| e.message))
    });
}

/// Follows rel="next" up to `pages` pages, folding each page's body into `acc`.
fn paged(
    url: String,
    h: Vec<(String, String)>,
    pages: u32,
    acc: f64,
    add: fn(&Value) -> f64,
    done: Box<dyn FnOnce(Result<f64, String>)>,
) {
    get(&url, &h.clone(), move |r| match r {
        Err(e) => done(Err(e)),
        Ok((body, next)) => {
            let acc = acc + add(&body);
            match next {
                Some(next) if pages > 1 => paged(next, h, pages - 1, acc, add, done),
                _ => done(Ok(acc)),
            }
        }
    });
}

/// Unread notifications (GET /notifications, all=false), counted across pages.
fn unread_notifications(token: &str, done: Box<dyn FnOnce(Result<f64, String>)>) {
    paged(
        format!("{API}/notifications?per_page=50"),
        headers(token),
        10,
        0.0,
        |b| b.as_array().map_or(0, Vec::len) as f64,
        done,
    );
}

fn github_mark(size: f32) -> El {
    badge("#24292f", "G", Some(size), None)
}

fn open_notifications() {
    launch("https://github.com/notifications");
}

fn token_of(ctx: &Ctx) -> String {
    ctx.get_str("token").trim().to_string()
}

// ---------------------------------------------------------------- GitHub: powiadomienia

#[derive(Clone, PartialEq)]
struct Unread {
    unread: f64,
    demo: bool,
    error: String,
}

struct UnreadState {
    data: Store<Unread>,
    refresh: Refresher,
}

fn github() -> Definition {
    define(
        Meta {
            kind: "online-github",
            name: "GitHub",
            description: "Nieprzeczytane powiadomienia GitHub. Kliknięcie otwiera github.com/notifications.",
            category: Category::Productivity,
        },
        |ctx| {
            let demo = Unread {
                unread: 7.0,
                demo: true,
                error: String::new(),
            };
            let data = Store::new(demo.clone());
            let (d, c) = (data.clone(), ctx.clone());
            let load = move |finish: Finish| {
                let token = token_of(&c);
                if token.is_empty() {
                    d.set(demo.clone());
                    return finish();
                }
                let d = d.clone();
                unread_notifications(
                    &token,
                    Box::new(move |r| {
                        d.update(|s| match r {
                            Ok(n) => {
                                s.unread = n;
                                s.demo = false;
                                s.error.clear();
                            }
                            Err(e) => s.error = error_text(&e),
                        });
                        finish();
                    }),
                );
            };
            let f = data.clone();
            let refresh = refresh(ctx, 2 * 60_000, load, move || !f.get().error.is_empty());
            UnreadState { data, refresh }
        },
        |state: &UnreadState, ctx, preview| {
            let s = state.data.get().clone();
            let l = ui::tile::lines();
            let shown = if s.unread > 499.0 {
                "500+".to_string()
            } else {
                int(s.unread)
            };
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let mut lines = vec![format!("Nieprzeczytane powiadomienia: {}", int(s.unread))];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "API GitHub (/notifications)",
                    "Kliknij, aby otworzyć powiadomienia",
                    Some("podaj token w ustawieniach"),
                ));
                lines
            };
            let color = if s.unread > 0.0 { ui::TEXT } else { ui::MUTED };
            let sub = if !s.error.is_empty() {
                "błąd"
            } else if s.demo {
                "nowe · demo"
            } else {
                "nowe"
            };
            let sub_color = if s.error.is_empty() { ui::MUTED } else { ui::DANGER };
            Tile::new()
                .icon(brand_icon("github", None))
                .width(112)
                .value(shown.clone(), Some(color))
                .on_click(open_notifications)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(github_mark(18.0))
                .child(
                    column()
                        .s(|st| st.flex(1).gap(l.gap))
                        .child(text(shown).s(|st| st.font_size(l.primary).weight(700).fg(color).tabular()))
                        .child(text(sub).s(|st| st.font_size(l.secondary - 2.0).fg(sub_color))),
                )
                .build()
        },
    )
    .config(token_config)
    .settings(vec![token_setting()])
    .menu(|state: &UnreadState, _| {
        vec![vec![
            MenuItem::new("Otwórz powiadomienia", open_notifications).icon("bell"),
            refresh_item(&state.refresh),
        ]]
    })
}

// ---------------------------------------------------------------- GitHub: przegląd

#[derive(Clone, PartialEq)]
struct Overview {
    login: String,
    unread: f64,
    prs: f64,
    stars: f64,
    demo: bool,
    error: String,
}

struct OverviewState {
    data: Store<Overview>,
    refresh: Refresher,
}

fn overview_demo() -> Overview {
    Overview {
        login: String::new(),
        unread: 7.0,
        prs: 3.0,
        stars: 1284.0,
        demo: true,
        error: String::new(),
    }
}

/// Notifications, open PRs and stars of `login`, at once.
fn overview_load(token: String, login: String, data: Store<Overview>, finish: Finish) {
    let h = headers(&token);
    let q = uri_encode(&format!("is:pr is:open author:{login}"));
    let h2 = h.clone();
    let h3 = h.clone();
    let tasks: Vec<Task<Result<f64, String>>> = vec![
        Box::new(move |k| unread_notifications(&token, k)),
        Box::new(move |k| {
            get(&format!("{API}/search/issues?q={q}&per_page=1"), &h2, move |r| {
                k(r.map(|(b, _)| b["total_count"].as_f64().unwrap_or(0.0)))
            })
        }),
        Box::new(move |k| {
            paged(
                format!("{API}/user/repos?per_page=100&affiliation=owner"),
                h3,
                20,
                0.0,
                |b| {
                    b.as_array()
                        .map(|repos| repos.iter().filter_map(|r| r["stargazers_count"].as_f64()).sum())
                        .unwrap_or(0.0)
                },
                k,
            )
        }),
    ];
    join_all(tasks, move |all| {
        match all.into_iter().collect::<Result<Vec<f64>, String>>() {
            Ok(v) => data.update(|s| {
                s.login = login;
                (s.unread, s.prs, s.stars) = (v[0], v[1], v[2]);
                s.demo = false;
                s.error.clear();
            }),
            Err(e) => data.update(|s| {
                s.login = login;
                s.error = error_text(&e);
            }),
        }
        finish();
    });
}

fn overview() -> Definition {
    define(
        Meta {
            kind: "online-github-overview",
            name: "GitHub: przegląd",
            description: "Nieprzeczytane powiadomienia, Twoje otwarte PR-y i suma gwiazdek Twoich repozytoriów.",
            category: Category::Productivity,
        },
        |ctx| {
            let data = Store::new(overview_demo());
            let (d, c) = (data.clone(), ctx.clone());
            // The login /user gave, with the token it was asked with: another token asks again.
            let who: Rc<RefCell<(String, String)>> = Rc::default();
            let load = move |finish: Finish| {
                let token = token_of(&c);
                if token.is_empty() {
                    d.set(overview_demo());
                    return finish();
                }
                let known = {
                    let w = who.borrow();
                    (w.0 == token && !w.1.is_empty()).then(|| w.1.clone())
                };
                if let Some(login) = known {
                    return overview_load(token, login, d.clone(), finish);
                }
                let (d, who) = (d.clone(), who.clone());
                get(&format!("{API}/user"), &headers(&token), move |r| match r {
                    Ok((body, _)) => {
                        let login = body["login"].as_str().unwrap_or("").to_string();
                        *who.borrow_mut() = (token.clone(), login.clone());
                        overview_load(token, login, d, finish)
                    }
                    Err(e) => {
                        d.update(|s| s.error = error_text(&e));
                        finish();
                    }
                });
            };
            let f = data.clone();
            let refresh = refresh(ctx, 5 * 60_000, load, move || !f.get().error.is_empty());
            OverviewState { data, refresh }
        },
        |state: &OverviewState, ctx, preview| {
            let s = state.data.get().clone();
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let n = s.unread as usize;
                let mut lines = vec![
                    format!(
                        "{}: {} {}",
                        if s.login.is_empty() { "GitHub" } else { &s.login },
                        int(s.unread),
                        plural_pl(
                            n,
                            "nieprzeczytane powiadomienie",
                            "nieprzeczytane powiadomienia",
                            "nieprzeczytanych powiadomień"
                        )
                    ),
                    format!(
                        "{} {}",
                        int(s.prs),
                        plural_pl(
                            s.prs as usize,
                            "Twój otwarty pull request",
                            "Twoje otwarte pull requesty",
                            "Twoich otwartych pull requestów"
                        )
                    ),
                    format!(
                        "{} {} łącznie w Twoich repozytoriach",
                        int(s.stars),
                        plural_pl(s.stars as usize, "gwiazdka", "gwiazdki", "gwiazdek")
                    ),
                ];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "API GitHub",
                    "Kliknij, aby otworzyć powiadomienia",
                    Some("podaj token w ustawieniach"),
                ));
                lines
            };
            let unread_color = if s.unread > 0.0 { ui::BLUE } else { ui::MUTED };
            Tile::new()
                .icon(brand_icon("github", None))
                .width(176)
                .value(int(s.unread), Some(unread_color))
                .on_click(open_notifications)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(
                    column()
                        .s(|st| st.flex(1).gap(1))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6))
                                .child(github_mark(14.0))
                                .child(title(
                                    if s.login.is_empty() { "GitHub" } else { &s.login },
                                    s.demo,
                                    &s.error,
                                )),
                        )
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(8))
                                .child(stat(
                                    "powiad.",
                                    int(s.unread),
                                    Some(if s.unread > 0.0 { ui::BLUE } else { ui::TEXT }),
                                ))
                                .child(stat("PR-y", int(s.prs), None))
                                .child(stat("★", compact(s.stars), None)),
                        ),
                )
                .build()
        },
    )
    .config(token_config)
    .settings(vec![token_setting()])
    .menu(|state: &OverviewState, _| {
        vec![vec![
            MenuItem::new("Otwórz powiadomienia", open_notifications).icon("bell"),
            MenuItem::new("Moje pull requesty", || launch("https://github.com/pulls")).icon("chevron-right"),
            refresh_item(&state.refresh),
        ]]
    })
}

// ---------------------------------------------------------------- GitHub: aktywność

#[derive(Clone, Debug, PartialEq)]
struct Day {
    count: f64,
    /// YYYY-MM-DD.
    date: String,
}

const LEVELS: [&str; 4] = ["#0e4429", "#006d32", "#26a641", "#39d353"];

fn iso_date(y: i64, m: i64, d: i64) -> String {
    format!("{y}-{m:02}-{d:02}")
}

/// 26 weeks of sample days, today last (the same pseudo-random series as the original).
fn demo_days() -> Vec<Day> {
    let t = crate::services::clock::local::local_time(now_ms());
    let mut out = Vec::new();
    let mut seed: i64 = 7;
    for i in (0..7 * 26).rev() {
        seed = (seed * 9301 + 49297) % 233_280;
        let r = seed as f64 / 233_280.0;
        let (y, m, d, ..) = utc_fields(utc_ms(t.wYear as i64, t.wMonth as i64, t.wDay as i64 - i, 12, 0, 0));
        let count = if i < 9 {
            1.0 + (r * 6.0).floor()
        } else if r < 0.3 {
            0.0
        } else {
            (r * 10.0).floor()
        };
        out.push(Day {
            count,
            date: iso_date(y, m, d),
        });
    }
    out
}

/// Days in a row with contributions ending today (or yesterday, if today is still empty).
fn current_streak(days: &[Day]) -> usize {
    let mut i = days.len();
    if i > 0 && days[i - 1].count == 0.0 {
        i -= 1;
    }
    days[..i].iter().rev().take_while(|d| d.count > 0.0).count()
}

const CALENDAR: &str = "query { viewer { login contributionsCollection { contributionCalendar { totalContributions weeks { contributionDays { contributionCount date } } } } } }";

#[derive(Clone, PartialEq)]
struct Activity {
    login: String,
    days: Vec<Day>,
    total: f64,
    demo: bool,
    error: String,
}

struct ActivityState {
    data: Store<Activity>,
    refresh: Refresher,
}

fn activity_demo() -> Activity {
    Activity {
        login: String::new(),
        days: demo_days(),
        total: 1432.0,
        demo: true,
        error: String::new(),
    }
}

/// The contribution calendar of a GraphQL answer: (login, days, total).
fn parse_calendar(data: &Value) -> (String, Vec<Day>, f64) {
    let cal = &data["viewer"]["contributionsCollection"]["contributionCalendar"];
    let days = cal["weeks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .flat_map(|w| w["contributionDays"].as_array().cloned().unwrap_or_default())
        .map(|d| Day {
            count: d["contributionCount"].as_f64().unwrap_or(0.0),
            date: d["date"].as_str().unwrap_or("").to_string(),
        })
        .collect();
    (
        data["viewer"]["login"].as_str().unwrap_or("").to_string(),
        days,
        cal["totalContributions"].as_f64().unwrap_or(0.0),
    )
}

fn dni(n: usize) -> &'static str {
    if n == 1 { "dzień" } else { "dni" }
}

fn activity_view(state: &ActivityState, ctx: &Ctx, preview: bool) -> El {
    let s = state.data.get().clone();
    let gap = 1.0f32;
    let cell = 3f64.max(((ui::tile::height() - 8.0 - gap as f64 * 6.0) / 7.0).floor()) as f32;
    // Compact (side-edge column): the last weeks that fit the tile's width.
    let fit = if compact_view(preview) {
        1.0f64.max(((compact_width() + gap as f64) / (cell + gap) as f64).floor())
    } else {
        f64::INFINITY
    };
    let configured = ctx.get_f64("weeks", 16.0);
    let configured = if configured == 0.0 || configured.is_nan() {
        16.0
    } else {
        configured
    };
    let weeks = fit.min(4f64.max(26f64.min(configured))) as usize;
    // Align the grid on weeks (Sunday first, like GitHub): pad the last column after today.
    let days = &s.days;
    let last_dow = days
        .last()
        .and_then(|d| {
            let p: Vec<i64> = d.date.split('-').filter_map(|x| x.parse().ok()).collect();
            (p.len() == 3).then(|| utc_day(utc_ms(p[0], p[1], p[2], 12, 0, 0)))
        })
        .unwrap_or(6) as usize;
    let tail = 6 - last_dow;
    let shown = &days[days.len().saturating_sub((weeks * 7).saturating_sub(tail))..];
    let mut cells: Vec<Option<&Day>> = shown.iter().map(Some).collect();
    cells.extend(std::iter::repeat_n(None, tail));
    while cells.len() < weeks * 7 {
        cells.insert(0, None);
    }
    let max = shown.iter().map(|d| d.count).fold(1.0, f64::max);
    let color = |d: Option<&Day>| match d {
        None => "rgba(0,0,0,0)",
        Some(d) if d.count == 0.0 => ui::TRACK,
        Some(d) => LEVELS[(((d.count / max) * 4.0 - 1e-9).floor().max(0.0) as usize).min(3)],
    };
    let columns: Vec<El> = (0..weeks)
        .map(|w| {
            column().s(|st| st.gap(gap)).children(
                cells[w * 7..w * 7 + 7]
                    .iter()
                    .map(|d| view().s(|st| st.w(cell).h(cell).radius(1.5).bg(color(*d)))),
            )
        })
        .collect();
    // The weeks side by side; a compact tile keeps the grid a row (its own compact form).
    let grid = row().s(|st| st.gap(gap)).children(columns);
    let grid = grid.clone().compact_alt(grid);
    let streak = current_streak(days);
    let l = ui::tile::lines();
    let login = s.login.clone();
    let tip_data = state.data.clone();
    let tip = move || {
        let s = tip_data.get().clone();
        let streak = current_streak(&s.days);
        let mut lines = vec![
            format!(
                "Bieżąca seria: {streak} {} z wkładami",
                if streak == 1 { "dzień z rzędu" } else { "dni z rzędu" }
            ),
            format!(
                "{} {} w ostatnich 12 miesiącach",
                int(s.total),
                plural_pl(s.total as usize, "wkład", "wkłady", "wkładów")
            ),
            format!(
                "Siatka: {weeks} {} wstecz, mocniejszy kolor = więcej wkładów danego dnia",
                plural_pl(weeks, "tydzień", "tygodnie", "tygodni")
            ),
        ];
        lines.extend(source_lines(
            s.demo,
            &s.error,
            "API GitHub (contributionsCollection)",
            "Kliknij, aby otworzyć swój profil",
            Some("podaj token w ustawieniach"),
        ));
        lines
    };
    let sub = if !s.error.is_empty() {
        "błąd".to_string()
    } else {
        format!("{} w roku{}", compact(s.total), if s.demo { " · demo" } else { "" })
    };
    let sub_color = if s.error.is_empty() { ui::MUTED } else { ui::DANGER };
    Tile::new()
        .padding(Sides::x(10.0).left(8.0))
        .on_click(move || {
            launch(&if login.is_empty() {
                "https://github.com".to_string()
            } else {
                format!("https://github.com/{login}")
            })
        })
        .tip(&format!("tip:{}", ctx.instance_id()), tip)
        .preview(preview)
        .child(grid)
        .child(
            column()
                .s(|st| st.gap(l.gap))
                .child(text(format!("{streak} {}", dni(streak))).s(|st| {
                    st.font_size(l.primary)
                        .weight(700)
                        .fg(if streak > 0 { ui::GREEN } else { ui::MUTED })
                        .tabular()
                }))
                .child(text(sub).s(|st| st.font_size(l.secondary - 2.0).fg(sub_color))),
        )
        .build()
}

fn activity() -> Definition {
    define(
        Meta {
            kind: "online-github-activity",
            name: "GitHub: aktywność",
            description: "Siatka wkładów z ostatnich tygodni i bieżąca seria dni (GraphQL contributionsCollection).",
            category: Category::Productivity,
        },
        |ctx| {
            let data = Store::new(activity_demo());
            let (d, c) = (data.clone(), ctx.clone());
            let load = move |finish: Finish| {
                let token = token_of(&c);
                if token.is_empty() {
                    d.set(activity_demo());
                    return finish();
                }
                let d = d.clone();
                rt::spawn(
                    move || {
                        let h = headers(&token);
                        let refs: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                        graphql(&format!("{API}/graphql"), CALENDAR, json!({}), &refs, "GitHub").map_err(|e| e.message)
                    },
                    move |r| {
                        d.update(|s| match r {
                            Ok(data) => {
                                let (login, days, total) = parse_calendar(&data);
                                (s.login, s.days, s.total) = (login, days, total);
                                s.demo = false;
                                s.error.clear();
                            }
                            Err(e) => s.error = error_text(&e),
                        });
                        finish();
                    },
                );
            };
            let f = data.clone();
            let refresh = refresh(ctx, 30 * 60_000, load, move || !f.get().error.is_empty());
            ActivityState { data, refresh }
        },
        activity_view,
    )
    .config(|| obj(json!({ "token": "", "weeks": "16" })))
    .settings(vec![
        token_setting(),
        Setting::choice("weeks", "Tygodnie w siatce", &[("8", "8"), ("16", "16"), ("26", "26")]),
    ])
    .menu(|state: &ActivityState, _| {
        let login = state.data.get().login.clone();
        vec![vec![
            MenuItem::new("Otwórz profil", move || launch(&format!("https://github.com/{login}")))
                .icon("chevron-right"),
            refresh_item(&state.refresh),
        ]]
    })
}

pub fn definitions() -> Vec<Definition> {
    vec![github(), overview(), activity()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days(counts: &[f64]) -> Vec<Day> {
        counts
            .iter()
            .map(|c| Day {
                count: *c,
                date: String::new(),
            })
            .collect()
    }

    #[test]
    fn streaks() {
        assert_eq!(current_streak(&days(&[1.0, 0.0, 2.0, 3.0, 1.0])), 3);
        // Today still empty: the streak ending yesterday counts.
        assert_eq!(current_streak(&days(&[4.0, 2.0, 0.0])), 2);
        assert_eq!(current_streak(&days(&[4.0, 0.0, 0.0])), 0);
        assert_eq!(current_streak(&[]), 0);
        let demo = demo_days();
        assert_eq!(demo.len(), 182);
        assert!(current_streak(&demo) >= 9);
    }

    #[test]
    fn contribution_calendar() {
        let data = json!({ "viewer": { "login": "ana", "contributionsCollection": { "contributionCalendar": {
            "totalContributions": 1432,
            "weeks": [
                { "contributionDays": [ { "contributionCount": 0, "date": "2026-11-15" }, { "contributionCount": 3, "date": "2026-11-16" } ] },
                { "contributionDays": [ { "contributionCount": 5, "date": "2026-11-22" } ] }
            ]
        } } } });
        let (login, days, total) = parse_calendar(&data);
        assert_eq!((login.as_str(), total, days.len()), ("ana", 1432.0, 3));
        assert_eq!(
            days[2],
            Day {
                count: 5.0,
                date: "2026-11-22".into()
            }
        );
    }
}
