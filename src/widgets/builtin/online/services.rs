//! Port of `src/widgets/builtin/online/services.tsx`: Linear, Supabase, Resend, Plausible and Dub.

use serde_json::{Value, json};

use super::github::obj;
use super::{
    Finish, Refresher, Task, badge, change_line, compact, error_text, int, join_all, one_row, percent_change, refresh,
    refresh_item, source_lines, stat, title, trend, uri_encode,
};
use crate::menu::MenuItem;
use crate::net::http::{graphql, post_json};
use crate::net::remote::remote_json;
use crate::rt;
use crate::services::clock::local::local_time;
use crate::services::clock::now_ms;
use crate::services::online_ical::{local_zone, parse_date, utc_fields, utc_ms};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, El, column, row, text, view};
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::{Tile, meter, sparkline};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const DAY_MS: f64 = 86_400_000.0;

/// Local midnight `n` days before today, as (epoch ms, "YYYY-MM-DD").
fn days_ago(n: i64) -> (f64, String) {
    let t = local_time(now_ms());
    let (y, m, d, ..) = utc_fields(utc_ms(t.wYear as i64, t.wMonth as i64, t.wDay as i64 - n, 12, 0, 0));
    let midnight = windows::Win32::Foundation::SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDay: d as u16,
        ..Default::default()
    };
    (
        crate::services::clock::local::from_local(&midnight),
        format!("{y}-{m:02}-{d:02}"),
    )
}

fn ymd(n: i64) -> String {
    days_ago(n).1
}

/// "Okres" of the analytics tiles: the days counted, compared with as many days before.
fn period_setting() -> Setting {
    Setting::choice("period", "Okres", &[("7", "7 dni"), ("30", "30 dni")])
        .describe("Zmiana porównuje z taką samą liczbą dni wcześniej.")
}

fn period_of(ctx: &Ctx) -> i64 {
    if ctx.get_str("period") == "30" { 30 } else { 7 }
}

fn str_of(ctx: &Ctx, key: &str) -> String {
    ctx.get_str(key).trim().to_string()
}

/// A GET through the remote cache: the body, or the error's message.
fn get(url: &str, headers: &[(String, String)], label: &str, done: impl FnOnce(Result<Value, String>) + 'static) {
    let refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    remote_json(url, &refs, label, move |r| {
        done(r.map(|(b, _)| b).map_err(|e| e.message))
    });
}

fn bearer(key: &str) -> Vec<(String, String)> {
    vec![("Authorization".into(), format!("Bearer {key}"))]
}

/// What `MetricTile` draws.
struct Metric<'a> {
    color: &'a str,
    letter: &'a str,
    /// The tool's own mark for the minimal tile (brand_icons); the letter badge otherwise.
    logo: Option<&'a str>,
    fg: Option<&'a str>,
    title: String,
    value: String,
    series: Vec<f64>,
    change: Option<f64>,
    demo: bool,
    error: String,
    spark_color: Option<&'a str>,
}

/// Shared tile: brand, title, big number, sparkline + trend.
fn metric_tile(
    m: Metric,
    ctx: &Ctx,
    preview: bool,
    on_click: impl Fn() + 'static,
    tip: impl Fn() -> Vec<String> + 'static,
) -> El {
    let icon = match m.logo {
        Some(logo) => brand_icon(logo, None),
        None => badge(m.color, m.letter, Some(ui::app::icon() as f32), m.fg),
    };
    let one = one_row();
    let mut chart = row()
        .s(|s| s.align(Align::Center).gap(6).h(18).hidden(one))
        .child(sparkline(
            &m.series,
            if m.change.is_none() { 156.0 } else { 112.0 },
            18.0,
            m.spark_color.unwrap_or(ui::GREEN),
        ));
    if let Some(c) = m.change {
        chart = chart.child(view().s(|s| s.flex(1).align(Align::End)).child(trend(c)));
    }
    Tile::new()
        .icon(icon)
        .value(m.value.clone(), None)
        .width(176)
        .on_click(on_click)
        .tip(&format!("tip:{}", ctx.instance_id()), tip)
        .preview(preview)
        .child(
            column()
                .s(|s| s.flex(1).gap(2))
                .child(
                    row()
                        .s(|s| s.align(Align::Center).gap(6))
                        .child(badge(m.color, m.letter, Some(14.0), m.fg))
                        .child(title(&m.title, m.demo, &m.error))
                        .child(m.change.filter(|_| one).map(trend))
                        .child(text(m.value).s(|s| s.font_size(12).weight(700).fg(ui::TEXT).tabular())),
                )
                .child(chart),
        )
        .build()
}

/// The state every service tile keeps: its data and its "Odśwież teraz".
struct Keyed<T> {
    data: Store<T>,
    refresh: Refresher,
}

/// Sets up a service tile: `load(ctx, data, finish)` every `minutes`, backing off while `error` is set.
fn keyed<T: Clone + 'static>(
    ctx: &Ctx,
    initial: T,
    minutes: u64,
    error: fn(&T) -> bool,
    load: fn(&Ctx, &Store<T>, Finish),
) -> Keyed<T> {
    let data = Store::new(initial);
    let (d, c) = (data.clone(), ctx.clone());
    let f = data.clone();
    let refresh = refresh(
        ctx,
        minutes * 60_000,
        move |finish| load(&c, &d, finish),
        move || error(&f.get()),
    );
    Keyed { data, refresh }
}

fn open_item(label: &str, url: &'static str) -> MenuItem {
    MenuItem::new(label, move || launch(url)).icon("chevron-right")
}

// ---------------------------------------------------------------- Linear

#[derive(Clone, Debug, PartialEq)]
struct Issue {
    identifier: String,
    title: String,
    url: String,
    state_type: String,
}

#[derive(Clone, PartialEq)]
struct LinearData {
    issues: Vec<Issue>,
    demo: bool,
    error: String,
}

fn demo_issues() -> Vec<Issue> {
    let i = |id: &str, title: &str, kind: &str| Issue {
        identifier: id.into(),
        title: title.into(),
        url: "https://linear.app".into(),
        state_type: kind.into(),
    };
    vec![
        i("ENG-142", "Naprawić logowanie przez SSO", "started"),
        i("ENG-139", "Cache tras API", "started"),
        i("ENG-131", "Przejrzeć onboarding", "unstarted"),
        i("ENG-120", "Zaktualizować zależności", "backlog"),
    ]
}

fn linear_demo() -> LinearData {
    LinearData {
        issues: demo_issues(),
        demo: true,
        error: String::new(),
    }
}

const LINEAR_QUERY: &str = r#"query { viewer { assignedIssues(first: 100, filter: { state: { type: { nin: ["completed", "canceled"] } } }) { nodes { identifier title url state { type name } } } } }"#;

fn parse_issues(data: &Value) -> Vec<Issue> {
    data["viewer"]["assignedIssues"]["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|n| Issue {
            identifier: n["identifier"].as_str().unwrap_or("").into(),
            title: n["title"].as_str().unwrap_or("").into(),
            url: n["url"].as_str().unwrap_or("").into(),
            state_type: n["state"]["type"].as_str().unwrap_or("").into(),
        })
        .collect()
}

fn linear_load(ctx: &Ctx, data: &Store<LinearData>, finish: Finish) {
    let key = str_of(ctx, "apiKey");
    if key.is_empty() {
        data.set(linear_demo());
        return finish();
    }
    let data = data.clone();
    rt::spawn(
        move || {
            graphql(
                "https://api.linear.app/graphql",
                LINEAR_QUERY,
                json!({}),
                &[("Authorization", &key)],
                "Linear",
            )
            .map_err(|e| e.message)
        },
        move |r| {
            data.update(|s| match r {
                Ok(d) => {
                    s.issues = parse_issues(&d);
                    s.demo = false;
                    s.error.clear();
                }
                Err(e) => s.error = error_text(&e),
            });
            finish();
        },
    );
}

fn linear() -> Definition {
    define(
        Meta {
            kind: "online-linear",
            name: "Linear",
            description: "Zgłoszenia przypisane do Ciebie i ile z nich jest w toku.",
            category: Category::Productivity,
        },
        |ctx| keyed(ctx, linear_demo(), 5, |s| !s.error.is_empty(), linear_load),
        |state: &Keyed<LinearData>, ctx, preview| {
            let s = state.data.get().clone();
            let started = s.issues.iter().filter(|i| i.state_type == "started").count();
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let started = s.issues.iter().filter(|i| i.state_type == "started").count();
                let mut lines = vec![
                    format!("Otwarte zgłoszenia przypisane do Ciebie: {}", s.issues.len()),
                    format!("W toku: {started} · pozostałe są w Todo lub Backlog"),
                ];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "API Linear (GraphQL)",
                    "Kliknij, aby otworzyć Linear; zgłoszenia są pod prawym przyciskiem",
                    None,
                ));
                lines
            };
            Tile::new()
                .icon(brand_icon("linear", None))
                .value(s.issues.len().to_string(), None)
                .width(150)
                .on_click(|| launch("https://linear.app"))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(
                    column()
                        .s(|st| st.flex(1).gap(1))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6))
                                .child(badge("#5e6ad2", "L", Some(14.0), None))
                                .child(title("Linear", s.demo, &s.error)),
                        )
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(8))
                                .child(stat("moje", s.issues.len().to_string(), None))
                                .child(stat(
                                    "w toku",
                                    started.to_string(),
                                    Some(if started > 0 { "#f2c94c" } else { ui::TEXT }),
                                )),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "apiKey": "" })))
    .settings(vec![
        Setting::text("apiKey", "Osobisty klucz API Linear", "lin_api_…", true)
            .describe("Settings → Security & access → Personal API keys. Pusty pokazuje przykładowe dane."),
    ])
    .menu(|state: &Keyed<LinearData>, _| {
        let issues = state.data.get().issues.clone();
        let (started, rest): (Vec<Issue>, Vec<Issue>) = issues.into_iter().partition(|i| i.state_type == "started");
        let items = started
            .into_iter()
            .chain(rest)
            .take(8)
            .map(|i| {
                let url = i.url.clone();
                MenuItem::new(&format!("{} · {}", i.identifier, i.title), move || launch(&url))
            })
            .collect();
        vec![
            items,
            vec![
                open_item("Otwórz Linear", "https://linear.app"),
                refresh_item(&state.refresh),
            ],
        ]
    })
}

// ---------------------------------------------------------------- Supabase

const SUPABASE_SERVICES: [&str; 5] = ["auth", "db", "rest", "realtime", "storage"];

#[derive(Clone, PartialEq)]
struct SupabaseData {
    healthy: usize,
    services: usize,
    down: Vec<String>,
    requests: f64,
    series: Vec<f64>,
    demo: bool,
    error: String,
}

fn supabase_demo() -> SupabaseData {
    SupabaseData {
        healthy: 5,
        services: 5,
        down: Vec::new(),
        requests: 48_210.0,
        series: vec![
            120.0, 180.0, 160.0, 240.0, 310.0, 280.0, 350.0, 420.0, 390.0, 460.0, 510.0, 480.0,
        ],
        demo: true,
        error: String::new(),
    }
}

/// Requests per bucket, oldest first: auth + REST + storage + realtime.
fn supabase_series(usage: &Value) -> Vec<f64> {
    let mut rows: Vec<&Value> = usage.as_array().map(|a| a.iter().collect()).unwrap_or_default();
    rows.sort_by(|a, b| {
        a["timestamp"]
            .as_str()
            .unwrap_or("")
            .cmp(b["timestamp"].as_str().unwrap_or(""))
    });
    rows.iter()
        .map(|b| {
            [
                "total_auth_requests",
                "total_rest_requests",
                "total_storage_requests",
                "total_realtime_requests",
            ]
            .iter()
            .map(|k| b[*k].as_f64().unwrap_or(0.0))
            .sum()
        })
        .collect()
}

fn supabase_url(ctx: &Ctx) -> String {
    let r = str_of(ctx, "projectRef");
    if r.is_empty() {
        "https://supabase.com/dashboard".into()
    } else {
        format!("https://supabase.com/dashboard/project/{r}")
    }
}

fn supabase_load(ctx: &Ctx, data: &Store<SupabaseData>, finish: Finish) {
    let token = str_of(ctx, "token");
    let project = str_of(ctx, "projectRef");
    if token.is_empty() || project.is_empty() {
        data.set(supabase_demo());
        return finish();
    }
    let h = bearer(&token);
    let base = format!("https://api.supabase.com/v1/projects/{}", uri_encode(&project));
    let query = SUPABASE_SERVICES
        .iter()
        .map(|s| format!("services={s}"))
        .collect::<Vec<_>>()
        .join("&");
    let (h1, h2) = (h.clone(), h);
    let (u1, u2) = (
        format!("{base}/health?{query}"),
        format!("{base}/analytics/endpoints/usage.api-counts?interval=1day"),
    );
    // The usage may fail (plan without analytics): only the health is required.
    let tasks: Vec<Task<Result<Value, String>>> = vec![
        Box::new(move |k| get(&u1, &h1, "Supabase", k)),
        Box::new(move |k| get(&u2, &h2, "Supabase", k)),
    ];
    let data = data.clone();
    join_all(tasks, move |mut all| {
        let usage = all.pop().and_then(Result::ok);
        match all.pop() {
            Some(Ok(health)) => data.update(|s| {
                let list = health.as_array().cloned().unwrap_or_default();
                s.services = list.len();
                s.healthy = list.iter().filter(|x| x["healthy"] == Value::Bool(true)).count();
                s.down = list
                    .iter()
                    .filter(|x| x["healthy"] != Value::Bool(true))
                    .map(|x| x["name"].as_str().unwrap_or("").to_string())
                    .collect();
                if let Some(u) = usage {
                    s.series = supabase_series(&u["result"]);
                    s.requests = s.series.iter().sum();
                }
                s.demo = false;
                s.error.clear();
            }),
            Some(Err(e)) => data.update(|s| s.error = error_text(&e)),
            None => {}
        }
        finish();
    });
}

fn supabase() -> Definition {
    define(
        Meta {
            kind: "online-supabase",
            name: "Supabase",
            description: "Kondycja usług projektu i żądania z ostatnich 24 h (Management API).",
            category: Category::Productivity,
        },
        |ctx| keyed(ctx, supabase_demo(), 5, |s| !s.error.is_empty(), supabase_load),
        |state: &Keyed<SupabaseData>, ctx, preview| {
            let s = state.data.get().clone();
            let ok = s.healthy == s.services;
            let project = str_of(ctx, "projectRef");
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let ok = s.healthy == s.services;
                let mut lines = vec![
                    format!(
                        "Żądania w ostatnich 24 h (auth, REST, storage i realtime): {}",
                        int(s.requests)
                    ),
                    if ok {
                        format!("Sprawne usługi: {} z {}", s.healthy, s.services)
                    } else {
                        format!("Z problemem: {}", s.down.join(", "))
                    },
                    "Wykres: żądania na godzinę".into(),
                ];
                let source = if project.is_empty() {
                    "Management API Supabase".to_string()
                } else {
                    format!("Management API Supabase, projekt {project}")
                };
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    &source,
                    "Kliknij, aby otworzyć projekt",
                    Some("podaj token i project ref"),
                ));
                lines
            };
            let url = supabase_url(ctx);
            metric_tile(
                Metric {
                    color: "#1c1c1c",
                    letter: "S",
                    logo: Some("supabase"),
                    fg: Some("#3ecf8e"),
                    title: if ok {
                        "Supabase".into()
                    } else {
                        format!("{} z awarią", s.services - s.healthy)
                    },
                    value: compact(s.requests),
                    series: s.series.clone(),
                    change: None,
                    demo: s.demo,
                    error: s.error.clone(),
                    spark_color: Some(if ok { "#3ecf8e" } else { ui::DANGER }),
                },
                ctx,
                preview,
                move || launch(&url),
                tip,
            )
        },
    )
    .config(|| obj(json!({ "token": "", "projectRef": "" })))
    .settings(vec![
        Setting::text("token", "Token dostępu Supabase", "sbp_…", true)
            .describe("Account → Access Tokens (sbp_…). Pusty pokazuje przykładowe dane."),
        Setting::text("projectRef", "Project ref", "abcdefghijklmnop", false),
    ])
    .menu(|state: &Keyed<SupabaseData>, ctx| {
        let down: Vec<MenuItem> = state
            .data
            .get()
            .down
            .iter()
            .map(|name| MenuItem::new(&format!("{name}: problem"), || {}).danger())
            .collect();
        let url = supabase_url(ctx);
        let mut sections = vec![
            down,
            vec![
                MenuItem::new("Otwórz projekt", move || launch(&url)).icon("chevron-right"),
                refresh_item(&state.refresh),
            ],
        ];
        sections.retain(|s| !s.is_empty());
        sections
    })
}

// ---------------------------------------------------------------- Resend

#[derive(Clone, PartialEq)]
struct ResendData {
    sent: f64,
    delivered: f64,
    series: Vec<f64>,
    demo: bool,
    error: String,
}

fn resend_demo() -> ResendData {
    ResendData {
        sent: 1580.0,
        delivered: 1552.0,
        series: vec![180.0, 210.0, 160.0, 240.0, 260.0, 230.0, 300.0],
        demo: true,
        error: String::new(),
    }
}

const DELIVERED: [&str; 3] = ["delivered", "opened", "clicked"];

/// Counts one page of e-mails into `acc` (sent, delivered, per day since `since`): true when the
/// page reached e-mails older than `since`.
fn count_emails(page: &[Value], since: f64, acc: &mut Counts) -> bool {
    let mut older = false;
    for email in page {
        let t = email["created_at"].as_str().and_then(parse_date);
        let Some(t) = t.filter(|t| *t >= since) else {
            older = true;
            continue;
        };
        acc.0 += 1.0;
        if DELIVERED.contains(&email["last_event"].as_str().unwrap_or("")) {
            acc.1 += 1.0;
        }
        acc.2[(((t - since) / DAY_MS).floor() as usize).min(6)] += 1.0;
    }
    older
}

/// Sent, delivered and sent per day.
type Counts = (f64, f64, Vec<f64>);

fn resend_page(
    key: String,
    since: f64,
    after: String,
    page: u32,
    mut acc: Counts,
    done: super::Then<Result<Counts, String>>,
) {
    let url = format!(
        "https://api.resend.com/emails?limit=100{}",
        if after.is_empty() {
            String::new()
        } else {
            format!("&after={after}")
        }
    );
    get(&url, &bearer(&key), "Resend", move |r| {
        let body = match r {
            Ok(b) => b,
            Err(e) => return done(Err(e)),
        };
        let list = body["data"].as_array().cloned().unwrap_or_default();
        let older = count_emails(&list, since, &mut acc);
        let more = body["has_more"].as_bool().unwrap_or(false);
        if older || !more || list.is_empty() || page + 1 >= 20 {
            return done(Ok(acc));
        }
        let after = list.last().and_then(|e| e["id"].as_str()).unwrap_or("").to_string();
        // Resend allows 2 requests per second.
        rt::set_timeout(600, move || resend_page(key, since, after, page + 1, acc, done));
    });
}

fn resend_load(ctx: &Ctx, data: &Store<ResendData>, finish: Finish) {
    let key = str_of(ctx, "apiKey");
    if key.is_empty() {
        data.set(resend_demo());
        return finish();
    }
    let since = days_ago(6).0;
    let data = data.clone();
    resend_page(
        key,
        since,
        String::new(),
        0,
        (0.0, 0.0, vec![0.0; 7]),
        Box::new(move |r| {
            data.update(|s| match r {
                Ok((sent, delivered, series)) => {
                    (s.sent, s.delivered, s.series) = (sent, delivered, series);
                    s.demo = false;
                    s.error.clear();
                }
                Err(e) => s.error = error_text(&e),
            });
            finish();
        }),
    );
}

fn delivery_rate(s: &ResendData) -> f64 {
    if s.sent > 0.0 {
        crate::util::js_round(s.delivered / s.sent * 100.0)
    } else {
        0.0
    }
}

fn resend() -> Definition {
    define(
        Meta {
            kind: "online-resend",
            name: "Resend",
            description: "E-maile wysłane w ostatnich 7 dniach i ile z nich dostarczono.",
            category: Category::Productivity,
        },
        |ctx| keyed(ctx, resend_demo(), 15, |s| !s.error.is_empty(), resend_load),
        |state: &Keyed<ResendData>, ctx, preview| {
            let s = state.data.get().clone();
            let rate = delivery_rate(&s);
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let rate = delivery_rate(&s);
                let mut lines = vec![
                    format!("E-maile wysłane w ostatnich 7 dniach: {}", int(s.sent)),
                    format!(
                        "Dostarczone: {} ({rate}%): ostatnie zdarzenie to dostarczenie, otwarcie lub kliknięcie",
                        int(s.delivered)
                    ),
                ];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "API Resend (lista e-maili)",
                    "Kliknij, aby otworzyć e-maile w Resend",
                    None,
                ));
                lines
            };
            let tone = if rate >= 95.0 {
                ui::GREEN
            } else if rate >= 80.0 {
                ui::ORANGE
            } else {
                ui::DANGER
            };
            Tile::new()
                .icon(brand_icon("resend", None))
                .value(compact(s.sent), None)
                .width(190)
                .on_click(|| launch("https://resend.com/emails"))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(
                    column()
                        .s(|st| st.flex(1).gap(2))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6))
                                .child(badge("#000", "R", Some(14.0), None))
                                .child(title("Resend", s.demo, &s.error))
                                .child(
                                    text(compact(s.sent)).s(|st| st.font_size(12).weight(700).fg(ui::TEXT).tabular()),
                                ),
                        )
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(6).h(18).hidden(one_row()))
                                .child(meter(rate / 100.0, 84.0, Some(tone), None))
                                .child(view().s(|st| st.flex(1).align(Align::End)).child(
                                    text(format!("{rate}% dostarczono")).s(move |st| {
                                        st.font_size(10)
                                            .weight(700)
                                            .fg(if rate >= 95.0 { ui::GREEN } else { ui::TEXT })
                                            .tabular()
                                    }),
                                )),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "apiKey": "" })))
    .settings(vec![
        Setting::text("apiKey", "Klucz API Resend", "re_…", true)
            .describe("Wymaga uprawnienia Full access, aby wyświetlić listę e-maili. Pusty pokazuje przykładowe dane."),
    ])
    .menu(|state: &Keyed<ResendData>, _| {
        vec![vec![
            open_item("Otwórz e-maile w Resend", "https://resend.com/emails"),
            refresh_item(&state.refresh),
        ]]
    })
}

// ---------------------------------------------------------------- Plausible

#[derive(Clone, PartialEq)]
struct Visits {
    value: f64,
    previous: f64,
    change: f64,
    series: Vec<f64>,
    demo: bool,
    error: String,
}

fn plausible_demo() -> Visits {
    Visits {
        value: 3605.0,
        previous: 3055.0,
        change: 18.0,
        series: vec![410.0, 455.0, 390.0, 520.0, 610.0, 580.0, 640.0],
        demo: true,
        error: String::new(),
    }
}

fn plausible_host(ctx: &Ctx) -> String {
    let h = str_of(ctx, "host");
    let h = if h.is_empty() {
        "https://plausible.io".to_string()
    } else {
        h
    };
    h.trim_end_matches('/').to_string()
}

fn plausible_url(ctx: &Ctx) -> String {
    let host = plausible_host(ctx);
    let site = str_of(ctx, "siteId");
    if site.is_empty() {
        host
    } else {
        format!("{host}/{}", uri_encode(&site))
    }
}

/// The first metric of the first result of a Stats API v2 answer.
fn first_metric(r: &Value) -> f64 {
    r["results"][0]["metrics"][0].as_f64().unwrap_or(0.0)
}

/// Visitors per day for the last `n` days (oldest first) from a `time:day` answer.
fn daily_series(r: &Value, n: i64) -> Vec<f64> {
    let rows = r["results"].as_array().cloned().unwrap_or_default();
    (0..n)
        .map(|i| {
            let day = ymd(n - 1 - i);
            rows.iter()
                .find(|row| {
                    row["dimensions"][0]
                        .as_str()
                        .is_some_and(|d| d.get(..10) == Some(day.as_str()))
                })
                .and_then(|row| row["metrics"][0].as_f64())
                .unwrap_or(0.0)
        })
        .collect()
}

fn plausible_load(ctx: &Ctx, data: &Store<Visits>, finish: Finish) {
    let key = str_of(ctx, "apiKey");
    let site = str_of(ctx, "siteId");
    if key.is_empty() || site.is_empty() {
        data.set(plausible_demo());
        return finish();
    }
    let url = format!("{}/api/v2/query", plausible_host(ctx));
    let n = period_of(ctx);
    let week = json!([ymd(n - 1), ymd(0)]);
    let before = json!([ymd(2 * n - 1), ymd(n)]);
    let bodies = [
        json!({ "site_id": site, "metrics": ["visitors"], "date_range": week }),
        json!({ "site_id": site, "metrics": ["visitors"], "date_range": before }),
        json!({ "site_id": site, "metrics": ["visitors"], "date_range": week, "dimensions": ["time:day"] }),
    ];
    let tasks: Vec<Task<Result<Value, String>>> = bodies
        .into_iter()
        .map(|body| {
            let (url, key) = (url.clone(), key.clone());
            Box::new(move |k: Box<dyn FnOnce(Result<Value, String>)>| {
                rt::spawn(
                    move || {
                        let auth = format!("Bearer {key}");
                        post_json(&url, &body, &[("Authorization", &auth)], "Plausible").map_err(|e| e.message)
                    },
                    k,
                )
            }) as Task<_>
        })
        .collect();
    let data = data.clone();
    join_all(tasks, move |all| {
        match all.into_iter().collect::<Result<Vec<Value>, String>>() {
            Ok(r) => {
                let (value, prev) = (first_metric(&r[0]), first_metric(&r[1]));
                data.set(Visits {
                    value,
                    previous: prev,
                    change: percent_change(value, prev),
                    series: daily_series(&r[2], n),
                    demo: false,
                    error: String::new(),
                });
            }
            Err(e) => data.update(|s| s.error = error_text(&e)),
        }
        finish();
    });
}

fn plausible() -> Definition {
    define(
        Meta {
            kind: "online-plausible",
            name: "Plausible",
            description: "Odwiedzający w ostatnich 7 dniach i zmiana względem poprzedniego tygodnia (Stats API v2).",
            category: Category::Productivity,
        },
        |ctx| keyed(ctx, plausible_demo(), 10, |s| !s.error.is_empty(), plausible_load),
        |state: &Keyed<Visits>, ctx, preview| {
            let s = state.data.get().clone();
            let n = period_of(ctx);
            let site = ctx.get_str("siteId");
            let tip_data = state.data.clone();
            let tip_site = site.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let mut lines = vec![
                    format!("Unikalni odwiedzający w ostatnich {n} dniach: {}", int(s.value)),
                    format!(
                        "{} względem poprzednich {n} dni ({})",
                        change_line(s.change),
                        int(s.previous)
                    ),
                    "Wykres: odwiedzający dziennie".into(),
                ];
                let source = if tip_site.is_empty() {
                    "Stats API Plausible".to_string()
                } else {
                    format!("Stats API Plausible, {tip_site}")
                };
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    &source,
                    "Kliknij, aby otworzyć panel Plausible",
                    Some("podaj klucz i witrynę"),
                ));
                lines
            };
            let url = plausible_url(ctx);
            metric_tile(
                Metric {
                    color: "#5850ec",
                    letter: "P",
                    logo: Some("plausibleanalytics"),
                    fg: None,
                    title: if site.is_empty() { "Plausible".into() } else { site },
                    value: compact(s.value),
                    series: s.series.clone(),
                    change: Some(s.change),
                    demo: s.demo,
                    error: s.error.clone(),
                    spark_color: Some("#818cf8"),
                },
                ctx,
                preview,
                move || launch(&url),
                tip,
            )
        },
    )
    .config(|| obj(json!({ "apiKey": "", "siteId": "", "host": "https://plausible.io", "period": "7" })))
    .settings(vec![
        Setting::text("apiKey", "Klucz Stats API", "", true)
            .describe("Account settings → API Keys (typ Stats API). Pusty pokazuje przykładowe dane."),
        Setting::text("siteId", "Witryna (domena)", "przyklad.pl", false),
        Setting::text("host", "Serwer", "https://plausible.io", false).describe("Dla Plausible na własnym serwerze."),
        period_setting(),
    ])
    .menu(|state: &Keyed<Visits>, ctx| {
        let url = plausible_url(ctx);
        vec![vec![
            MenuItem::new("Otwórz panel Plausible", move || launch(&url)).icon("chevron-right"),
            refresh_item(&state.refresh),
        ]]
    })
}

// ---------------------------------------------------------------- Dub

fn dub_demo() -> Visits {
    Visits {
        value: 904.0,
        previous: 807.0,
        change: 12.0,
        series: vec![88.0, 120.0, 96.0, 140.0, 132.0, 170.0, 158.0],
        demo: true,
        error: String::new(),
    }
}

/// Clicks per day, oldest first, from a timeseries answer.
fn dub_days(body: &Value) -> Vec<f64> {
    let mut rows: Vec<&Value> = body.as_array().map(|a| a.iter().collect()).unwrap_or_default();
    rows.sort_by(|a, b| a["start"].as_str().unwrap_or("").cmp(b["start"].as_str().unwrap_or("")));
    rows.iter().map(|d| d["clicks"].as_f64().unwrap_or(0.0)).collect()
}

/// The last `n` days and the `n` before them (`slice(-n)`, `slice(-2n, -n)`).
fn split_period(days: &[f64], n: usize) -> (Vec<f64>, Vec<f64>) {
    let len = days.len();
    let week = days[len.saturating_sub(n)..].to_vec();
    let prev = days[len.saturating_sub(2 * n)..len.saturating_sub(n)].to_vec();
    (week, prev)
}

fn dub_load(ctx: &Ctx, data: &Store<Visits>, finish: Finish) {
    let key = str_of(ctx, "apiKey");
    if key.is_empty() {
        data.set(dub_demo());
        return finish();
    }
    let n = period_of(ctx);
    let url = format!(
        "https://api.dub.co/analytics?event=clicks&groupBy=timeseries&interval={}&timezone={}",
        if n > 7 { "90d" } else { "30d" },
        uri_encode(&local_zone())
    );
    let data = data.clone();
    get(&url, &bearer(&key), "Dub", move |r| {
        match r {
            Ok(body) => {
                let (week, prev) = split_period(&dub_days(&body), n as usize);
                let clicks: f64 = week.iter().sum();
                let before: f64 = prev.iter().sum();
                data.set(Visits {
                    value: clicks,
                    previous: before,
                    change: percent_change(clicks, before),
                    series: week,
                    demo: false,
                    error: String::new(),
                });
            }
            Err(e) => data.update(|s| s.error = error_text(&e)),
        }
        finish();
    });
}

fn dub() -> Definition {
    define(
        Meta {
            kind: "online-dub",
            name: "Dub",
            description: "Kliknięcia Twoich linków w ostatnich 7 dniach i zmiana względem poprzedniego tygodnia.",
            category: Category::Productivity,
        },
        |ctx| keyed(ctx, dub_demo(), 10, |s| !s.error.is_empty(), dub_load),
        |state: &Keyed<Visits>, ctx, preview| {
            let s = state.data.get().clone();
            let n = period_of(ctx);
            let tip_data = state.data.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let mut lines = vec![
                    format!("Kliknięcia Twoich linków w ostatnich {n} dniach: {}", int(s.value)),
                    format!(
                        "{} względem poprzednich {n} dni ({})",
                        change_line(s.change),
                        int(s.previous)
                    ),
                    "Wykres: kliknięcia dziennie".into(),
                ];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "API analityki Dub",
                    "Kliknij, aby otworzyć Dub",
                    None,
                ));
                lines
            };
            metric_tile(
                Metric {
                    color: "#000",
                    letter: "D",
                    logo: None,
                    fg: None,
                    title: format!("Dub · {n} dni"),
                    value: compact(s.value),
                    series: s.series.clone(),
                    change: Some(s.change),
                    demo: s.demo,
                    error: s.error.clone(),
                    spark_color: Some("#f97316"),
                },
                ctx,
                preview,
                || launch("https://app.dub.co"),
                tip,
            )
        },
    )
    .config(|| obj(json!({ "apiKey": "", "period": "7" })))
    .settings(vec![
        Setting::text("apiKey", "Klucz API Dub", "dub_…", true)
            .describe("Workspace → Settings → API Keys (odczyt analityki). Pusty pokazuje przykładowe dane."),
        period_setting(),
    ])
    .menu(|state: &Keyed<Visits>, _| {
        vec![vec![
            open_item("Otwórz Dub", "https://app.dub.co"),
            refresh_item(&state.refresh),
        ]]
    })
}

pub fn definitions() -> Vec<Definition> {
    vec![linear(), supabase(), resend(), plausible(), dub()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_issues() {
        let data = json!({ "viewer": { "assignedIssues": { "nodes": [
            { "identifier": "ENG-1", "title": "A", "url": "https://linear.app/x/1", "state": { "type": "started", "name": "In Progress" } },
            { "identifier": "ENG-2", "title": "B", "url": "https://linear.app/x/2", "state": { "type": "backlog", "name": "Backlog" } }
        ] } } });
        let issues = parse_issues(&data);
        assert_eq!(issues.len(), 2);
        assert_eq!(
            (issues[0].identifier.as_str(), issues[0].state_type.as_str()),
            ("ENG-1", "started")
        );
    }

    #[test]
    fn supabase_usage() {
        let usage = json!([
            { "timestamp": "2026-11-26T11:00:00Z", "total_auth_requests": 5, "total_rest_requests": 10 },
            { "timestamp": "2026-11-26T10:00:00Z", "total_auth_requests": 1, "total_storage_requests": 2, "total_realtime_requests": 3 },
        ]);
        assert_eq!(supabase_series(&usage), [6.0, 15.0]);
        assert!(supabase_series(&Value::Null).is_empty());
    }

    #[test]
    fn resend_pages() {
        let since = utc_ms(2026, 11, 20, 0, 0, 0);
        let page = [
            json!({ "id": "a", "created_at": "2026-11-26 10:00:00.123+00", "last_event": "delivered" }),
            json!({ "id": "b", "created_at": "2026-11-21 10:00:00+00", "last_event": "bounced" }),
            json!({ "id": "c", "created_at": "2026-11-20 00:00:01+00", "last_event": "clicked" }),
            json!({ "id": "d", "created_at": "2026-11-19 23:59:59+00", "last_event": "delivered" }),
        ];
        let mut acc = (0.0, 0.0, vec![0.0; 7]);
        assert!(count_emails(&page, since, &mut acc));
        assert_eq!((acc.0, acc.1), (3.0, 2.0));
        assert_eq!(acc.2, [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn analytics_series() {
        let days: Vec<f64> = (1..=16).map(f64::from).collect();
        let (week, prev) = split_period(&days, 7);
        assert_eq!(week, [10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0]);
        assert_eq!(prev, [3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
        let (week, prev) = split_period(&[1.0, 2.0], 7);
        assert_eq!((week, prev), (vec![1.0, 2.0], vec![]));
        let body = json!([
            { "start": "2026-11-26T00:00:00.000Z", "clicks": 3 },
            { "start": "2026-11-25T00:00:00.000Z", "clicks": 5 },
        ]);
        assert_eq!(dub_days(&body), [5.0, 3.0]);
        let r = json!({ "results": [
            { "dimensions": [format!("{}T00:00:00", ymd(0))], "metrics": [7] },
            { "dimensions": [ymd(2)], "metrics": [4] },
        ] });
        assert_eq!(daily_series(&r, 3), [4.0, 0.0, 7.0]);
        assert_eq!(first_metric(&json!({ "results": [ { "metrics": [3605] } ] })), 3605.0);
        assert_eq!(first_metric(&json!({ "results": [] })), 0.0);
    }
}
