//! The to-do list of one to-do widget: one-off tasks and routines. A routine is something done
//! again on chosen weekdays: it is ticked afresh each day it is due, and the days it was done make
//! its streak (due days in a row). Both live in the widget's config: the tasks in `tasks` (one
//! text, ";" between tasks, "x " before a done one, so the gallery's text field edits them too),
//! the routines in `routines` (a list of `{text, days, done}`).

use serde_json::{Value, json};

use crate::services::clock::local::local_time;
use crate::services::clock::now_ms;
use crate::widgets::Ctx;

// ---------------------------------------------------------------- tasks

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub text: String,
    pub done: bool,
}

/// `^\s*(?:\[x\]|x|✓)\s+` (any case): what is left of a done task's line.
fn done_rest(s: &str) -> Option<&str> {
    let t = s.trim_start();
    for marker in ["[x]", "[X]", "x", "X", "✓"] {
        if let Some(rest) = t.strip_prefix(marker)
            && rest.starts_with(char::is_whitespace)
        {
            return Some(rest.trim_start());
        }
    }
    None
}

pub fn parse_tasks(raw: &str) -> Vec<Task> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match done_rest(s) {
            Some(rest) => Task {
                text: rest.trim().to_string(),
                done: true,
            },
            None => Task {
                text: s.strip_prefix("[ ]").map_or(s, str::trim_start).to_string(),
                done: false,
            },
        })
        .collect()
}

pub fn format_tasks(tasks: &[Task]) -> String {
    tasks
        .iter()
        .map(|t| {
            if t.done {
                format!("x {}", t.text)
            } else if done_rest(&t.text).is_some() || t.text.starts_with("[ ]") {
                // An open task that reads like a done one ("x marks the spot") keeps its box.
                format!("[ ] {}", t.text)
            } else {
                t.text.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// A typed item's text as it is kept: one line, single spaces, no ";" (it separates the tasks).
pub fn clean(text: &str) -> String {
    text.replace(';', ",").split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------- days

/// Days since 1970-01-01 of a calendar date (proleptic Gregorian).
pub fn civil_day(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(if month <= 2 { year - 1 } else { year });
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The weekday of a day number, 0 = Monday … 6 = Sunday (1970-01-01 was a Thursday).
pub fn weekday(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

/// Today's local day number.
pub fn today() -> i64 {
    let t = local_time(now_ms());
    civil_day(i32::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay))
}

const WEEKDAYS_PL: [&str; 7] = [
    "poniedziałek",
    "wtorek",
    "środa",
    "czwartek",
    "piątek",
    "sobota",
    "niedziela",
];
const MONTHS_PL: [&str; 12] = [
    "stycznia",
    "lutego",
    "marca",
    "kwietnia",
    "maja",
    "czerwca",
    "lipca",
    "sierpnia",
    "września",
    "października",
    "listopada",
    "grudnia",
];

/// "sobota, 28 listopada".
pub fn date_label(now: f64) -> String {
    let t = local_time(now);
    let day = civil_day(i32::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay));
    format!(
        "{}, {} {}",
        WEEKDAYS_PL[weekday(day)],
        t.wDay,
        MONTHS_PL[(usize::from(t.wMonth).max(1) - 1).min(11)]
    )
}

// ---------------------------------------------------------------- routines

/// Weekday masks: bit 0 is Monday, bit 6 Sunday.
pub const DAILY: u8 = 0x7f;
pub const WORKDAYS: u8 = 0x1f;
pub const WEEKEND: u8 = 0x60;

/// The weekdays' letters and short names, Monday first.
pub const DAY_LETTERS: [&str; 7] = ["P", "W", "Ś", "C", "P", "S", "N"];
pub const DAY_SHORT: [&str; 7] = ["pn", "wt", "śr", "cz", "pt", "sob", "nd"];
pub const DAY_NAMES: [&str; 7] = [
    "Poniedziałek",
    "Wtorek",
    "Środa",
    "Czwartek",
    "Piątek",
    "Sobota",
    "Niedziela",
];

/// How far back the done days are kept (and a streak is counted).
const HISTORY_DAYS: i64 = 400;

#[derive(Clone, Debug, PartialEq)]
pub struct Routine {
    pub text: String,
    /// The weekdays it is due (DAILY, WORKDAYS…); 0 = paused.
    pub days: u8,
    /// The day numbers it was done on, ascending.
    pub done: Vec<i64>,
}

/// One of the last days of a routine, for its row of dots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Done,
    Missed,
    /// Not due that day.
    Off,
    /// Today, due and not done yet.
    Open,
}

impl Routine {
    pub fn new(text: &str, days: u8) -> Routine {
        Routine {
            text: text.to_string(),
            days,
            done: Vec::new(),
        }
    }

    pub fn due(&self, day: i64) -> bool {
        self.days & (1 << weekday(day)) != 0
    }

    pub fn done_on(&self, day: i64) -> bool {
        self.done.binary_search(&day).is_ok()
    }

    pub fn set_done(&mut self, day: i64, on: bool) {
        match (self.done.binary_search(&day), on) {
            (Err(at), true) => self.done.insert(at, day),
            (Ok(at), false) => {
                self.done.remove(at);
            }
            _ => {}
        }
        let oldest = day - HISTORY_DAYS;
        self.done.retain(|&d| d > oldest);
    }

    /// Due days in a row it was done, back from today. Today counts once done; until then the
    /// streak still stands on the days before.
    pub fn streak(&self, today: i64) -> u32 {
        if self.days == 0 {
            return 0;
        }
        let mut n = 0;
        let mut d = if self.due(today) && !self.done_on(today) {
            today - 1
        } else {
            today
        };
        while d > today - HISTORY_DAYS {
            if self.due(d) {
                if !self.done_on(d) {
                    break;
                }
                n += 1;
            }
            d -= 1;
        }
        n
    }

    /// The last `n` days, oldest first, ending today.
    pub fn marks(&self, today: i64, n: i64) -> Vec<Mark> {
        (today - n + 1..=today)
            .map(|d| {
                if self.done_on(d) {
                    Mark::Done
                } else if !self.due(d) {
                    Mark::Off
                } else if d == today {
                    Mark::Open
                } else {
                    Mark::Missed
                }
            })
            .collect()
    }

    /// "Codziennie", "Dni robocze", "Weekendy", "pn, śr, pt".
    pub fn schedule(&self) -> String {
        schedule_label(self.days)
    }
}

pub fn schedule_label(days: u8) -> String {
    match days & DAILY {
        DAILY => "Codziennie".into(),
        WORKDAYS => "Dni robocze".into(),
        WEEKEND => "Weekendy".into(),
        0 => "Wstrzymana".into(),
        d => (0..7)
            .filter(|i| d & (1 << i) != 0)
            .map(|i| DAY_SHORT[i])
            .collect::<Vec<_>>()
            .join(", "),
    }
}

pub fn parse_routines(v: &Value) -> Vec<Routine> {
    let Some(list) = v.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|r| {
            let text = clean(r.get("text")?.as_str()?);
            if text.is_empty() {
                return None;
            }
            let days = r
                .get("days")
                .and_then(Value::as_u64)
                .map_or(DAILY, |d| (d as u8) & DAILY);
            let mut done: Vec<i64> = r
                .get("done")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            done.sort_unstable();
            done.dedup();
            Some(Routine { text, days, done })
        })
        .collect()
}

pub fn routines_value(routines: &[Routine]) -> Value {
    Value::Array(
        routines
            .iter()
            .map(|r| json!({ "text": r.text, "days": r.days, "done": r.done }))
            .collect(),
    )
}

// ---------------------------------------------------------------- one widget's list

pub fn tasks(ctx: &Ctx) -> Vec<Task> {
    parse_tasks(&ctx.get_str("tasks"))
}

pub fn routines(ctx: &Ctx) -> Vec<Routine> {
    parse_routines(&ctx.get("routines"))
}

fn with_tasks(ctx: &Ctx, f: impl FnOnce(&mut Vec<Task>)) {
    let mut t = tasks(ctx);
    f(&mut t);
    ctx.set("tasks", Value::String(format_tasks(&t)));
}

fn with_routines(ctx: &Ctx, f: impl FnOnce(&mut Vec<Routine>)) {
    let mut r = routines(ctx);
    f(&mut r);
    ctx.set("routines", routines_value(&r));
}

/// Moves item `i` by `delta` places (kept in the list).
fn shift<T>(list: &mut [T], i: usize, delta: i32) {
    if i >= list.len() {
        return;
    }
    let to = (i as i64 + i64::from(delta)).clamp(0, list.len() as i64 - 1) as usize;
    if to < i {
        list[to..=i].rotate_right(1);
    } else {
        list[i..=to].rotate_left(1);
    }
}

pub fn add_task(ctx: &Ctx, text: &str) -> bool {
    let text = clean(text);
    if text.is_empty() {
        return false;
    }
    with_tasks(ctx, |t| t.push(Task { text, done: false }));
    true
}

pub fn set_task_done(ctx: &Ctx, i: usize, done: bool) {
    with_tasks(ctx, |t| {
        if let Some(task) = t.get_mut(i) {
            task.done = done;
        }
    });
}

pub fn toggle_task(ctx: &Ctx, i: usize) {
    with_tasks(ctx, |t| {
        if let Some(task) = t.get_mut(i) {
            task.done = !task.done;
        }
    });
}

/// A new text; an empty one removes the task.
pub fn rename_task(ctx: &Ctx, i: usize, text: &str) {
    let text = clean(text);
    with_tasks(ctx, |t| {
        if i >= t.len() {
            return;
        }
        if text.is_empty() {
            t.remove(i);
        } else {
            t[i].text = text;
        }
    });
}

pub fn remove_task(ctx: &Ctx, i: usize) {
    with_tasks(ctx, |t| {
        if i < t.len() {
            t.remove(i);
        }
    });
}

pub fn move_task(ctx: &Ctx, i: usize, delta: i32) {
    with_tasks(ctx, |t| shift(t, i, delta));
}

pub fn clear_done(ctx: &Ctx) {
    with_tasks(ctx, |t| t.retain(|t| !t.done));
}

/// The task becomes a daily routine.
pub fn task_to_routine(ctx: &Ctx, i: usize) {
    let Some(task) = tasks(ctx).get(i).cloned() else { return };
    with_routines(ctx, |r| r.push(Routine::new(&task.text, DAILY)));
    remove_task(ctx, i);
}

pub fn add_routine(ctx: &Ctx, text: &str, days: u8) -> bool {
    let text = clean(text);
    if text.is_empty() {
        return false;
    }
    with_routines(ctx, |r| r.push(Routine::new(&text, days)));
    true
}

pub fn set_routine_done(ctx: &Ctx, i: usize, day: i64, done: bool) {
    with_routines(ctx, |r| {
        if let Some(routine) = r.get_mut(i) {
            routine.set_done(day, done);
        }
    });
}

pub fn toggle_routine(ctx: &Ctx, i: usize, day: i64) {
    with_routines(ctx, |r| {
        if let Some(routine) = r.get_mut(i) {
            let on = !routine.done_on(day);
            routine.set_done(day, on);
        }
    });
}

/// A new text; an empty one removes the routine.
pub fn rename_routine(ctx: &Ctx, i: usize, text: &str) {
    let text = clean(text);
    with_routines(ctx, |r| {
        if i >= r.len() {
            return;
        }
        if text.is_empty() {
            r.remove(i);
        } else {
            r[i].text = text;
        }
    });
}

pub fn remove_routine(ctx: &Ctx, i: usize) {
    with_routines(ctx, |r| {
        if i < r.len() {
            r.remove(i);
        }
    });
}

pub fn move_routine(ctx: &Ctx, i: usize, delta: i32) {
    with_routines(ctx, |r| shift(r, i, delta));
}

pub fn set_routine_days(ctx: &Ctx, i: usize, days: u8) {
    with_routines(ctx, |r| {
        if let Some(routine) = r.get_mut(i) {
            routine.days = days & DAILY;
        }
    });
}

/// Turns one weekday of a routine on or off.
pub fn toggle_routine_day(ctx: &Ctx, i: usize, weekday: usize) {
    with_routines(ctx, |r| {
        if let Some(routine) = r.get_mut(i) {
            routine.days ^= 1 << weekday.min(6);
        }
    });
}

// ---------------------------------------------------------------- the day

/// An item of the list, by its index in its own list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Task(usize),
    Routine(usize),
}

/// What is to do today: the routines due today and every task, with their indexes.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    pub today: i64,
    pub routines: Vec<(usize, Routine)>,
    pub tasks: Vec<(usize, Task)>,
}

impl Day {
    pub fn new(tasks: Vec<Task>, routines: Vec<Routine>, today: i64) -> Day {
        Day {
            today,
            routines: routines.into_iter().enumerate().filter(|(_, r)| r.due(today)).collect(),
            tasks: tasks.into_iter().enumerate().collect(),
        }
    }

    pub fn read(ctx: &Ctx) -> Day {
        Day::new(tasks(ctx), routines(ctx), today())
    }

    pub fn total(&self) -> usize {
        self.routines.len() + self.tasks.len()
    }

    pub fn done(&self) -> usize {
        self.routines.iter().filter(|(_, r)| r.done_on(self.today)).count()
            + self.tasks.iter().filter(|(_, t)| t.done).count()
    }

    pub fn left(&self) -> usize {
        self.total() - self.done()
    }

    pub fn all_done(&self) -> bool {
        self.total() > 0 && self.left() == 0
    }

    /// The open items, the tasks first, then today's routines.
    pub fn open(&self) -> Vec<(Item, &str)> {
        let tasks = self
            .tasks
            .iter()
            .filter(|(_, t)| !t.done)
            .map(|(i, t)| (Item::Task(*i), t.text.as_str()));
        let routines = self
            .routines
            .iter()
            .filter(|(_, r)| !r.done_on(self.today))
            .map(|(i, r)| (Item::Routine(*i), r.text.as_str()));
        tasks.chain(routines).collect()
    }

    pub fn next(&self) -> Option<(Item, String)> {
        self.open().first().map(|(item, text)| (*item, text.to_string()))
    }
}

/// Ticks an item off (or back on) for `day`.
pub fn set_done(ctx: &Ctx, item: Item, day: i64, done: bool) {
    match item {
        Item::Task(i) => set_task_done(ctx, i, done),
        Item::Routine(i) => set_routine_done(ctx, i, day, done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_round_trip() {
        let t = parse_tasks("Revisar; x Feito ;[x] Também;  ✓ Ok; [ ] Aberto; ;xis");
        assert_eq!(
            t.iter().map(|t| (t.text.as_str(), t.done)).collect::<Vec<_>>(),
            vec![
                ("Revisar", false),
                ("Feito", true),
                ("Também", true),
                ("Ok", true),
                ("Aberto", false),
                ("xis", false)
            ]
        );
        assert_eq!(format_tasks(&t[..2]), "Revisar; x Feito");
        // An open task that starts like a done one stays open.
        let odd = vec![Task {
            text: "x marks the spot".into(),
            done: false,
        }];
        assert_eq!(parse_tasks(&format_tasks(&odd)), odd);
        assert_eq!(clean("  a;  b \n c "), "a, b c");
    }

    #[test]
    fn day_numbers() {
        assert_eq!(civil_day(1970, 1, 1), 0);
        assert_eq!(civil_day(2000, 3, 1), 11_017);
        assert_eq!(civil_day(1969, 12, 31), -1);
        // 2026-11-28 is a Saturday, 2026-11-30 a Monday.
        assert_eq!(weekday(civil_day(2026, 11, 28)), 5);
        assert_eq!(weekday(civil_day(2026, 11, 30)), 0);
        assert_eq!(weekday(-1), 2);
    }

    #[test]
    fn streaks() {
        let mon = civil_day(2026, 11, 23);
        let mut r = Routine::new("Woda", DAILY);
        for d in mon..mon + 4 {
            r.set_done(d, true);
        }
        // Done Mon-Thu; on Friday, not done yet, the streak still stands.
        assert_eq!(r.streak(mon + 4), 4);
        r.set_done(mon + 4, true);
        assert_eq!(r.streak(mon + 4), 5);
        // A day missed breaks it.
        assert_eq!(r.streak(mon + 6), 0);
        // Workdays only: the weekend between does not break it.
        let mut w = Routine::new("Praca", WORKDAYS);
        for d in [mon + 3, mon + 4, mon + 7] {
            w.set_done(d, true);
        }
        assert_eq!(w.streak(mon + 7), 3);
        assert!(!w.due(mon + 5) && w.due(mon + 7));
        assert_eq!(
            w.marks(mon + 7, 5),
            vec![Mark::Done, Mark::Done, Mark::Off, Mark::Off, Mark::Done]
        );
        // Unticking takes the day back out.
        w.set_done(mon + 7, false);
        assert_eq!(w.streak(mon + 7), 2);
        assert_eq!(w.marks(mon + 7, 1), vec![Mark::Open]);
    }

    #[test]
    fn routines_round_trip_and_labels() {
        let mut r = Routine::new("Trening", 0b0010101);
        r.set_done(100, true);
        r.set_done(98, true);
        let back = parse_routines(&routines_value(std::slice::from_ref(&r)));
        assert_eq!(back, vec![r]);
        assert_eq!(schedule_label(DAILY), "Codziennie");
        assert_eq!(schedule_label(WORKDAYS), "Dni robocze");
        assert_eq!(schedule_label(0b0010101), "pn, śr, pt");
        assert_eq!(parse_routines(&json!([{ "text": " " }, { "text": "A" }])).len(), 1);
    }

    #[test]
    fn the_day() {
        let sat = civil_day(2026, 11, 28);
        let mut done = Routine::new("Woda", DAILY);
        done.set_done(sat, true);
        let day = Day::new(
            parse_tasks("x Raport; Sprint"),
            vec![done, Routine::new("Praca", WORKDAYS), Routine::new("Bieg", DAILY)],
            sat,
        );
        // The workday routine is not due on Saturday.
        assert_eq!(day.routines.len(), 2);
        assert_eq!((day.done(), day.total()), (2, 4));
        assert_eq!(day.next(), Some((Item::Task(1), "Sprint".into())));
        assert_eq!(day.open().last().map(|o| o.0), Some(Item::Routine(2)));
        let mut list = vec![1, 2, 3, 4];
        shift(&mut list, 3, -2);
        assert_eq!(list, vec![1, 4, 2, 3]);
        shift(&mut list, 0, 9);
        assert_eq!(list, vec![4, 2, 3, 1]);
    }
}
