//! Port of `src/services/launcher-screen-time.ts`: screen time, which app is in front while the
//! user is at the computer.
//!
//! Time is credited to the app in front when the foreground changes (shell events), and by one
//! timer set for the moment the user would count as away (last input from GetLastInputInfo + 5
//! min): when it fires with input since, the time so far is credited and it is set again; with
//! none, the user is away and nothing counts until the next input (cursor/caret WinEvent),
//! foreground change, unlock or display on. The app is the one the dock's app list marks active
//! (`desktop().active_key`), so it carries the same identity the taskbar groups by
//! (AppUserModelID, package or exe). Away (no input for 5 min, the session locked or the display
//! off) counts nothing. Daily totals live in screen-time.json next to the dock's config.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::config::config_dir;
use crate::native::launcher_idle::idle_ms;
use crate::native::shell_events::{ShellEvent, await_input, on_shell_event};
use crate::rt;
use crate::services::clock::local::{local_time, next_hour};
use crate::services::clock::now_ms;
use crate::services::exit::on_exit;
use crate::services::windows::{DESKTOP, windows_poller};
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

const IDLE_MS: f64 = 5.0 * 60_000.0;
/// A gap longer than this between two samples (sleep, a stalled loop) is not counted.
const MAX_STEP_S: f64 = IDLE_MS / 1000.0 + 90.0;
const KEEP_DAYS: f64 = 14.0;
const DAY_MS: f64 = 86_400_000.0;
/// Two pieces of the same app this close (s) join into one span of the timeline.
const SPAN_GAP_S: f64 = 90.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppUsage {
    #[serde(default)]
    pub name: String,
    /// What the app's icon is read from and what starts it (as `RunningApp::exe`).
    #[serde(default)]
    pub exe: String,
    #[serde(default)]
    pub seconds: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DayUsage {
    #[serde(default)]
    pub total: f64,
    /// Seconds per hour of the day, 24 entries.
    #[serde(default = "zero_hours")]
    pub hours: Vec<f64>,
    #[serde(default)]
    pub apps: BTreeMap<String, AppUsage>,
    /// [start, end, key] in seconds since midnight: what was in front when.
    #[serde(default)]
    pub spans: Vec<(f64, f64, String)>,
}

fn zero_hours() -> Vec<f64> {
    vec![0.0; 24]
}

impl Default for DayUsage {
    fn default() -> Self {
        DayUsage {
            total: 0.0,
            hours: zero_hours(),
            apps: BTreeMap::new(),
            spans: Vec::new(),
        }
    }
}

type Days = BTreeMap<String, DayUsage>;

/// Bumped on every counted sample, so views that read it redraw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenTime {
    pub rev: u64,
    pub current: String,
}

thread_local! {
    pub static SCREEN_TIME: Store<ScreenTime> = Store::default();
    static DAYS: RefCell<Option<Days>> = const { RefCell::new(None) };
    static DIRTY: Cell<bool> = const { Cell::new(false) };
    static LAST_SAMPLE: Cell<f64> = const { Cell::new(0.0) };
    static LAST_SAVE: Cell<f64> = const { Cell::new(0.0) };
    static IDLE_TIMER: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
    static USERS: Cell<usize> = const { Cell::new(0) };
    static STOP_TRACKING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static EXIT_HOOK: Cell<bool> = const { Cell::new(false) };
    static KIND_CACHE: RefCell<HashMap<String, AppKind>> = RefCell::new(HashMap::new());
}

fn file_path() -> std::path::PathBuf {
    config_dir().join("screen-time.json")
}

/// "YYYY-MM-DD" of the local day at `ms`.
pub fn day_key(ms: f64) -> String {
    let t = local_time(ms);
    format!("{}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

fn load() -> Days {
    let path = file_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Days::new();
    };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(days) => days,
        Err(e) => {
            elog!("[screen-time] could not read {}: {e}", path.display());
            Days::new()
        }
    }
}

fn with_days<R>(f: impl FnOnce(&mut Days) -> R) -> R {
    DAYS.with(|d| f(d.borrow_mut().get_or_insert_with(load)))
}

fn save() {
    if !DIRTY.with(Cell::get) || DAYS.with(|d| d.borrow().is_none()) {
        return;
    }
    let cutoff = day_key(now_ms() - KEEP_DAYS * DAY_MS);
    let json = with_days(|days| {
        days.retain(|k, _| k.as_str() >= cutoff.as_str());
        serde_json::to_string(days)
    });
    let written = json.map_err(|e| e.to_string()).and_then(|json| {
        std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
        std::fs::write(file_path(), json).map_err(|e| e.to_string())
    });
    match written {
        Ok(()) => {
            DIRTY.with(|d| d.set(false));
            LAST_SAVE.with(|s| s.set(now_ms()));
        }
        Err(e) => elog!("[screen-time] could not save: {e}"),
    }
}

/// The app to credit: its taskbar identity, name and what starts it.
#[derive(Clone, Debug)]
struct Credited {
    key: String,
    name: String,
    exe: String,
}

/// Adds [from, to) (ms) to the app, split at hour (and so day) boundaries.
fn credit(app: &Credited, from: f64, to: f64) {
    with_days(|all| {
        let mut t = from;
        while t < to {
            let date = local_time(t);
            let end = to.min(next_hour(t));
            let seconds = (end - t) / 1000.0;
            let day = all.entry(day_key(t)).or_default();
            let hour = date.wHour as usize;
            let start = (date.wHour as f64) * 3600.0 + (date.wMinute as f64) * 60.0 + date.wSecond as f64;
            day.total += seconds;
            if day.hours.len() < 24 {
                day.hours.resize(24, 0.0);
            }
            day.hours[hour] += seconds;
            let usage = day.apps.entry(app.key.clone()).or_insert_with(|| AppUsage {
                name: app.name.clone(),
                exe: app.exe.clone(),
                seconds: 0.0,
            });
            usage.seconds += seconds;
            if !app.name.is_empty() {
                usage.name.clone_from(&app.name);
            }
            if !app.exe.is_empty() {
                usage.exe.clone_from(&app.exe);
            }
            let stop = js_round(start + seconds);
            match day.spans.last_mut() {
                Some(last) if last.2 == app.key && start - last.1 <= SPAN_GAP_S => last.1 = stop,
                _ => day.spans.push((start, stop, app.key.clone())),
            }
            if end <= t {
                break;
            }
            t = end;
        }
    });
}

/// Credits the app in front since the last sample, up to when the user stopped counting as
/// present (last input + 5 min). Away, the baseline is dropped: the time until the user is back
/// never counts.
fn sample(away: bool) {
    let now = now_ms();
    let prev = LAST_SAMPLE.with(Cell::get);
    let idle = idle_ms();
    let away = away || idle > IDLE_MS;
    LAST_SAMPLE.with(|l| l.set(if away { 0.0 } else { now }));
    let app = DESKTOP.with(|d| {
        let d = d.get();
        if d.active_key.is_empty() {
            return None;
        }
        d.apps.iter().find(|a| a.key == d.active_key).map(|a| Credited {
            key: a.key.clone(),
            name: a.name.clone(),
            exe: a.exe.clone(),
        })
    });
    let current = match &app {
        Some(a) if !away => a.key.clone(),
        _ => String::new(),
    };
    SCREEN_TIME.with(|s| s.update_if_changed(|s| s.current = current));
    let Some(app) = app else { return };
    if prev == 0.0 || now - prev > MAX_STEP_S * 1000.0 {
        return;
    }
    let end = now.min(now - idle + IDLE_MS);
    if end <= prev {
        return;
    }
    credit(&app, prev, end);
    DIRTY.with(|d| d.set(true));
    SCREEN_TIME.with(|s| s.update(|s| s.rev += 1));
    if now - LAST_SAVE.with(Cell::get) > 60_000.0 {
        save();
    }
}

fn clear_idle_timer() {
    IDLE_TIMER.with(rt::clear_slot);
}

/// Sets the one timer at the moment the user would count as away; away, waits for the next input.
fn schedule_idle() {
    clear_idle_timer();
    let idle = idle_ms();
    if idle > IDLE_MS {
        await_input();
        return;
    }
    let id = rt::set_timeout((IDLE_MS - idle + 1000.0) as u64, || {
        IDLE_TIMER.with(|t| t.set(None));
        sample(false);
        schedule_idle();
    });
    IDLE_TIMER.with(|t| t.set(Some(id)));
}

/// Starts tracking (and the window list it reads); returns the release function. A foreground
/// change credits the app that was in front up to now: the shell event comes before the app list
/// moves on to the new one (`schedule_refresh`), so `active_key` is still the previous app. Keeps
/// counting behind a full-screen app: that app (a game, a video) is the one in front.
pub fn acquire_screen_time() -> Unsub {
    if USERS.with(|u| u.replace(u.get() + 1)) == 0 {
        start_tracking();
    }
    let released = Cell::new(false);
    Box::new(move || {
        if released.replace(true) {
            return;
        }
        let left = USERS.with(|u| {
            u.set(u.get().saturating_sub(1));
            u.get()
        });
        if left == 0
            && let Some(stop) = STOP_TRACKING.with(|s| s.borrow_mut().take())
        {
            stop();
        }
    })
}

fn start_tracking() {
    let release_windows = windows_poller();
    let locked = Rc::new(Cell::new(false));
    let screen_off = Rc::new(Cell::new(false));
    LAST_SAMPLE.with(|l| l.set(0.0));
    sample(false);
    schedule_idle();
    let off = on_shell_event(move |event| match event {
        ShellEvent::Foreground { .. } | ShellEvent::Input => {
            let away = locked.get() || screen_off.get();
            sample(away);
            if !away {
                schedule_idle();
            }
        }
        ShellEvent::Session { locked: l } | ShellEvent::Screen { on: l } => {
            if matches!(event, ShellEvent::Session { .. }) {
                locked.set(*l);
            } else {
                screen_off.set(!*l);
            }
            // Going away credits up to now; coming back starts counting again.
            let away = locked.get() || screen_off.get();
            sample(away);
            if away {
                clear_idle_timer();
            } else {
                schedule_idle();
            }
        }
        _ => {}
    });
    if !EXIT_HOOK.with(|h| h.replace(true)) {
        std::mem::forget(on_exit(save));
    }
    let stop: Box<dyn FnOnce()> = Box::new(move || {
        off();
        clear_idle_timer();
        sample(false);
        LAST_SAMPLE.with(|l| l.set(0.0));
        release_windows();
        save();
    });
    STOP_TRACKING.with(|s| *s.borrow_mut() = Some(stop));
}

/// Usage of one day ("YYYY-MM-DD"); an empty day when nothing was counted.
pub fn usage_of(key: &str) -> DayUsage {
    with_days(|d| d.get(key).cloned()).unwrap_or_default()
}

/// Today's usage.
pub fn usage_today() -> DayUsage {
    usage_of(&day_key(now_ms()))
}

/// One app's total over some days.
#[derive(Clone, Debug, PartialEq)]
pub struct TopApp {
    pub key: String,
    pub name: String,
    pub exe: String,
    pub seconds: f64,
}

/// The apps used in the last `count` days (today included), most used first.
pub fn top_apps(count: usize, limit: usize) -> Vec<TopApp> {
    let now = now_ms();
    let mut sum: Vec<TopApp> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    with_days(|all| {
        for i in 0..count {
            let Some(day) = all.get(&day_key(now - i as f64 * DAY_MS)) else {
                continue;
            };
            for (key, app) in &day.apps {
                let at = *index.entry(key.clone()).or_insert_with(|| {
                    sum.push(TopApp {
                        key: key.clone(),
                        name: app.name.clone(),
                        exe: app.exe.clone(),
                        seconds: 0.0,
                    });
                    sum.len() - 1
                });
                sum[at].seconds += app.seconds;
            }
        }
    });
    sum.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    sum.truncate(limit);
    sum
}

/// "2 h 05 min", "12 min", "<1 min".
pub fn format_duration(seconds: f64) -> String {
    let m = (seconds / 60.0).floor() as i64;
    if m < 1 {
        return "<1 min".into();
    }
    let h = m / 60;
    if h > 0 {
        format!("{h} h {:02} min", m % 60)
    } else {
        format!("{m} min")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppKind {
    Browser,
    Dev,
    Chat,
    Media,
    Office,
    Game,
    Other,
}

impl AppKind {
    pub fn label(self) -> &'static str {
        match self {
            AppKind::Browser => "Przeglądanie",
            AppKind::Dev => "Programowanie",
            AppKind::Chat => "Komunikacja",
            AppKind::Media => "Multimedia",
            AppKind::Office => "Biuro",
            AppKind::Game => "Gry",
            AppKind::Other => "Inne",
        }
    }
    pub fn color(self) -> &'static str {
        match self {
            AppKind::Browser => "#0a84ff",
            AppKind::Dev => "#bf5af2",
            AppKind::Chat => "#30d158",
            AppKind::Media => "#ff9f0a",
            AppKind::Office => "#64d2ff",
            AppKind::Game => "#ff453a",
            AppKind::Other => "#8e8e93",
        }
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// One alternative of the original's rules: `\b` before (`lead`), `\b` after (`tail`), else a
/// plain substring.
fn has(text: &str, word: &str, lead: bool, tail: bool) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(i, _)| {
        let before = i == 0 || !is_word(bytes[i - 1]);
        let j = i + word.len();
        let after = j == bytes.len() || !is_word(bytes[j]);
        (!lead || before) && (!tail || after)
    })
}

const KIND_RULES: [(AppKind, &[&str]); 6] = [
    (
        AppKind::Browser,
        &[
            "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc\\b", "zen\\b", "browser",
        ],
    ),
    (
        AppKind::Dev,
        &[
            "code",
            "devenv",
            "idea",
            "pycharm",
            "webstorm",
            "rider",
            "clion",
            "goland",
            "cursor",
            "zed",
            "sublime",
            "notepad++",
            "terminal",
            "\\bwt.exe",
            "powershell",
            "cmd.exe",
            "windsurf",
            "github",
            "git",
            "docker",
            "postman",
            "empryo",
        ],
    ),
    (
        AppKind::Chat,
        &[
            "teams",
            "slack",
            "discord",
            "whatsapp",
            "telegram",
            "zoom",
            "skype",
            "signal",
            "outlook",
            "thunderbird",
            "mail",
        ],
    ),
    (
        AppKind::Media,
        &[
            "spotify",
            "vlc",
            "music",
            "zune",
            "video",
            "netflix",
            "youtube",
            "obs",
            "photos",
            "mpc",
            "potplayer",
            "audacity",
            "premiere",
            "davinci",
            "photoshop",
            "figma",
        ],
    ),
    (
        AppKind::Office,
        &[
            "winword",
            "excel",
            "powerpnt",
            "onenote",
            "notion",
            "obsidian",
            "acrobat",
            "pdf",
            "libreoffice",
            "soffice",
            "notepad",
            "evernote",
        ],
    ),
    (
        AppKind::Game,
        &[
            "steam",
            "epicgames",
            "battle.net",
            "riot",
            "xbox",
            "gamebar",
            "minecraft",
            "\\games\\",
        ],
    ),
];

fn matches_rule(text: &str, rule: &str) -> bool {
    // "\b" written in a rule marks a word boundary there; "\games\" is a literal folder.
    if rule == "\\games\\" {
        return text.contains(rule);
    }
    let (lead, rest) = match rule.strip_prefix("\\b") {
        Some(r) => (true, r),
        None => (false, rule),
    };
    let (tail, word) = match rest.strip_suffix("\\b") {
        Some(w) => (true, w),
        None => (false, rest),
    };
    has(text, word, lead, tail)
}

/// A rough category of an app from its identity and name, for colouring the timeline.
pub fn kind_of(key: &str, app: Option<&AppUsage>) -> AppKind {
    if let Some(k) = KIND_CACHE.with(|c| c.borrow().get(key).copied()) {
        return k;
    }
    let text = format!(
        "{key} {} {}",
        app.map_or("", |a| a.exe.as_str()),
        app.map_or("", |a| a.name.as_str())
    )
    .to_lowercase();
    let kind = KIND_RULES
        .iter()
        .find(|(_, rules)| rules.iter().any(|r| matches_rule(&text, r)))
        .map_or(AppKind::Other, |(k, _)| *k);
    KIND_CACHE.with(|c| c.borrow_mut().insert(key.to_string(), kind));
    kind
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(30.0), "<1 min");
        assert_eq!(format_duration(12.0 * 60.0 + 5.0), "12 min");
        assert_eq!(format_duration(2.0 * 3600.0 + 5.0 * 60.0), "2 h 05 min");
    }

    #[test]
    fn kinds() {
        let k = |key: &str| kind_of(key, None);
        assert_eq!(
            k("c:\\program files\\google\\chrome\\application\\chrome.exe"),
            AppKind::Browser
        );
        assert_eq!(k("c:\\tools\\wt.exe"), AppKind::Dev);
        assert_eq!(k("c:\\tools\\newt.exe"), AppKind::Other);
        assert_eq!(k("shell:appsfolder\\thebrowsercompany.arc_x!arc"), AppKind::Browser);
        assert_eq!(k("c:\\search\\search.exe"), AppKind::Other);
        assert_eq!(k("d:\\games\\foo\\foo.exe"), AppKind::Game);
        assert_eq!(k("c:\\windows\\system32\\notepad.exe"), AppKind::Office);
        assert_eq!(k("c:\\program files\\notepad++\\notepad++.exe"), AppKind::Dev);
        assert_eq!(k("spotify.exe"), AppKind::Media);
    }

    #[test]
    fn credits_split_at_hours_and_join_spans() {
        let app = Credited {
            key: "test:screen-time".into(),
            name: "Test".into(),
            exe: String::new(),
        };
        DAYS.with(|d| *d.borrow_mut() = Some(Days::new()));
        let from = next_hour(now_ms()) - 30.0 * 60_000.0;
        credit(&app, from, from + 60.0 * 60_000.0);
        credit(&app, from + 61.0 * 60_000.0, from + 62.0 * 60_000.0);
        let total: f64 = DAYS.with(|d| d.borrow().as_ref().unwrap().values().map(|day| day.total).sum());
        assert!((total - 61.0 * 60.0).abs() < 1e-6);
        let spans: usize = DAYS.with(|d| d.borrow().as_ref().unwrap().values().map(|day| day.spans.len()).sum());
        // One span per day touched (the hour split keeps joining the same app's pieces).
        assert!(spans <= 2);
        let top = top_apps(2, 5);
        assert_eq!(top.first().map(|t| t.key.as_str()), Some("test:screen-time"));
    }
}
