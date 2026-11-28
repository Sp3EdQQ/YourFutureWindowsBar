//! Port of `src/widgets/builtin/online/leetcode.tsx`: solved problems (easy/medium/hard) and the
//! current streak of a public LeetCode profile.

use serde_json::{Value, json};

use super::github::obj;
use super::{Finish, Refresher, badge, error_text, int, refresh, refresh_item, source_lines};
use crate::menu::MenuItem;
use crate::net::http::graphql;
use crate::rt;
use crate::services::clock::now_ms;
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::{Align, TextAlign, column, row, text};
use crate::util::plural_pl;
use crate::widgets::brand_icons::brand_icon;
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

const QUERY: &str = "query userStats($username: String!) {
  matchedUser(username: $username) {
    submitStatsGlobal { acSubmissionNum { difficulty count } }
    userCalendar { streak totalActiveDays submissionCalendar }
  }
}";

const DAY_S: f64 = 86_400.0;

/// Days in a row (UTC, as LeetCode counts them) with a submission, ending today or yesterday.
fn current_streak(calendar: &Value, now_ms: f64) -> u32 {
    let active: std::collections::HashSet<i64> = calendar
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, n)| n.as_f64().is_some_and(|n| n > 0.0))
                .filter_map(|(t, _)| t.trim().parse::<f64>().ok())
                .map(|t| (t / DAY_S).floor() as i64)
                .collect()
        })
        .unwrap_or_default();
    let mut day = (now_ms / 1000.0 / DAY_S).floor() as i64;
    if !active.contains(&day) {
        day -= 1;
    }
    let mut streak = 0;
    while active.contains(&day) {
        streak += 1;
        day -= 1;
    }
    streak
}

#[derive(Clone, PartialEq)]
struct Stats {
    solved: f64,
    easy: f64,
    medium: f64,
    hard: f64,
    streak: u32,
    best: f64,
    demo: bool,
    error: String,
}

const DEMO: Stats = Stats {
    solved: 312.0,
    easy: 140.0,
    medium: 142.0,
    hard: 30.0,
    streak: 12,
    best: 41.0,
    demo: true,
    error: String::new(),
};

struct State {
    data: Store<Stats>,
    refresh: Refresher,
}

/// The stats of a `matchedUser` answer (Err: no such user).
fn parse_user(data: &Value, now: f64) -> Result<Stats, String> {
    let user = &data["matchedUser"];
    if user.is_null() {
        return Err("nie znaleziono użytkownika".into());
    }
    let n = |d: &str| {
        user["submitStatsGlobal"]["acSubmissionNum"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["difficulty"] == d))
            .and_then(|x| x["count"].as_f64())
            .unwrap_or(0.0)
    };
    let calendar: Value = user["userCalendar"]["submissionCalendar"]
        .as_str()
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(json!({}));
    Ok(Stats {
        solved: n("All"),
        easy: n("Easy"),
        medium: n("Medium"),
        hard: n("Hard"),
        streak: current_streak(&calendar, now),
        best: user["userCalendar"]["streak"].as_f64().unwrap_or(0.0),
        demo: false,
        error: String::new(),
    })
}

fn user_of(ctx: &Ctx) -> String {
    ctx.get_str("username").trim().to_string()
}

fn profile_url(user: &str) -> String {
    if user.is_empty() {
        "https://leetcode.com".into()
    } else {
        format!("https://leetcode.com/u/{user}/")
    }
}

fn days(n: f64) -> &'static str {
    if n == 1.0 { "dzień" } else { "dni" }
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "online-leetcode",
            name: "LeetCode",
            description: "Rozwiązane zadania (łatwe/średnie/trudne) i bieżąca seria publicznego profilu.",
            category: Category::Productivity,
        },
        |ctx| {
            let data = Store::new(DEMO);
            let (d, c) = (data.clone(), ctx.clone());
            let load = move |finish: Finish| {
                let username = user_of(&c);
                if username.is_empty() {
                    d.set(DEMO);
                    return finish();
                }
                let d = d.clone();
                rt::spawn(
                    move || {
                        graphql(
                            "https://leetcode.com/graphql",
                            QUERY,
                            json!({ "username": username }),
                            &[("Referer", "https://leetcode.com")],
                            "LeetCode",
                        )
                        .map_err(|e| e.message)
                    },
                    move |r| {
                        let r = r.and_then(|data| parse_user(&data, now_ms()));
                        d.update(|s| match r {
                            Ok(stats) => *s = stats,
                            Err(e) => s.error = error_text(&e),
                        });
                        finish();
                    },
                );
            };
            let f = data.clone();
            let refresh = refresh(ctx, 30 * 60_000, load, move || !f.get().error.is_empty());
            State { data, refresh }
        },
        |state: &State, ctx, preview| {
            let s = state.data.get().clone();
            let user = user_of(ctx);
            let tip_data = state.data.clone();
            let tip_user = user.clone();
            let tip = move || {
                let s = tip_data.get().clone();
                let mut lines = vec![
                    format!(
                        "{}: {} {}",
                        if tip_user.is_empty() { "LeetCode" } else { &tip_user },
                        int(s.solved),
                        plural_pl(
                            s.solved as usize,
                            "rozwiązane zadanie",
                            "rozwiązane zadania",
                            "rozwiązanych zadań"
                        )
                    ),
                    format!(
                        "Łatwe {} · Średnie {} · Trudne {}",
                        int(s.easy),
                        int(s.medium),
                        int(s.hard)
                    ),
                    format!(
                        "Bieżąca seria: {} {} · najdłuższa w roku: {}",
                        s.streak,
                        days(s.streak as f64),
                        int(s.best)
                    ),
                ];
                lines.extend(source_lines(
                    s.demo,
                    &s.error,
                    "publiczny profil LeetCode",
                    "Kliknij, aby otworzyć profil",
                    Some("podaj nazwę użytkownika w ustawieniach"),
                ));
                lines
            };
            let sub = if !s.error.is_empty() {
                "błąd"
            } else if s.demo {
                "rozwiązane · demo"
            } else {
                "rozwiązane"
            };
            let sub_color = if s.error.is_empty() { ui::MUTED } else { ui::DANGER };
            let small = |v: f64, color: &'static str| {
                text(int(v)).s(move |st| st.font_size(10).weight(600).fg(color).tabular())
            };
            let url = profile_url(&user);
            Tile::new()
                .icon(brand_icon("leetcode", None))
                .value(int(s.solved), None)
                .width(168)
                .on_click(move || launch(&url))
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .preview(preview)
                .child(badge("#ffa116", "L", Some(18.0), Some("#1a1a1a")))
                .child(
                    column()
                        .s(|st| st.flex(1).gap(1))
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(4))
                                .child(text(int(s.solved)).s(|st| st.font_size(12).weight(700).fg(ui::TEXT).tabular()))
                                .child(text(sub).s(|st| st.font_size(9).fg(sub_color))),
                        )
                        .child(
                            row()
                                .s(|st| st.align(Align::Center).gap(5))
                                .child(small(s.easy, "#00b8a3"))
                                .child(small(s.medium, "#ffc01e"))
                                .child(small(s.hard, "#ef4743"))
                                .child(text(format!("🔥 {}", s.streak)).s(|st| {
                                    st.font_size(10)
                                        .weight(700)
                                        .fg(if s.streak > 0 { ui::ORANGE } else { ui::FAINT })
                                        .tabular()
                                        .flex(1)
                                        .text_align(TextAlign::End)
                                })),
                        ),
                )
                .build()
        },
    )
    .config(|| obj(json!({ "username": "" })))
    .settings(vec![
        Setting::text("username", "Użytkownik LeetCode", "twoja-nazwa", false)
            .describe("Pusty pokazuje przykładowe dane."),
    ])
    .menu(|state: &State, ctx| {
        let s = state.data.get().clone();
        let url = profile_url(&user_of(ctx));
        vec![
            vec![
                MenuItem::new(
                    &format!(
                        "Łatwe {} · Średnie {} · Trudne {}",
                        int(s.easy),
                        int(s.medium),
                        int(s.hard)
                    ),
                    || {},
                ),
                MenuItem::new(
                    &format!("Najdłuższa seria w roku: {} {}", int(s.best), days(s.best)),
                    || {},
                ),
            ],
            vec![
                MenuItem::new("Otwórz profil", move || launch(&url)).icon("chevron-right"),
                refresh_item(&state.refresh),
            ],
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_and_streak() {
        let now = 1_795_718_700_000.0; // 26 Nov 2026 18:45 UTC
        let today = (now / 1000.0 / DAY_S).floor() * DAY_S;
        // Submissions yesterday and the two days before; nothing today yet.
        let cal = json!({
            (today - DAY_S).to_string(): 3,
            (today - 2.0 * DAY_S).to_string(): 1,
            (today - 3.0 * DAY_S).to_string(): 2,
            (today - 5.0 * DAY_S).to_string(): 4,
        })
        .to_string();
        let data = json!({ "matchedUser": {
            "submitStatsGlobal": { "acSubmissionNum": [
                { "difficulty": "All", "count": 312 }, { "difficulty": "Easy", "count": 140 },
                { "difficulty": "Medium", "count": 142 }, { "difficulty": "Hard", "count": 30 }
            ] },
            "userCalendar": { "streak": 41, "totalActiveDays": 120, "submissionCalendar": cal }
        } });
        let s = parse_user(&data, now).unwrap();
        assert_eq!(
            (s.solved, s.easy, s.medium, s.hard, s.best),
            (312.0, 140.0, 142.0, 30.0, 41.0)
        );
        assert_eq!(s.streak, 3);
        assert_eq!(
            parse_user(&json!({ "matchedUser": null }), now).err().as_deref(),
            Some("nie znaleziono użytkownika")
        );
    }
}
