//! Port of `src/services/windows.ts`: the running apps as the taskbar groups them, and what its
//! buttons do (activate, minimize, cycle, close, end task).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use windows::Win32::Foundation::HWND;

use crate::config::config_dir;
use crate::native::app_info::{SC_RESTORE, file_description, popup_system_menu, sys_command, window_app_id};
use crate::native::desktop::{open_uri, show_in_folder};
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::native::win32::{
    TopWindow, activate_desktop, activate_window, app_process_of, cloaked_off, close_window, exe_path_of,
    foreground_window, from_key, is_minimized, is_window_visible, key, list_taskbar_windows, minimize_window,
    monitor_of, owner_of, packaged_app_id, store_app_id, terminate_process, window_pid,
};
use crate::rt;
use crate::services::taskbar_prefs::{self, buttons_on_own_display_only, on_taskbar_prefs_change};
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Debug, PartialEq)]
pub struct AppWindow {
    pub hwnd: isize,
    pub title: String,
    pub minimized: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunningApp {
    /// The app's identity as the taskbar groups it: "shell:appsfolder\<id>" lower-cased, or the
    /// exe path for plain Win32 apps.
    pub key: String,
    /// What its icon is read from and what starts it again: the package entry or the exe.
    pub exe: String,
    /// The lower-cased program path behind the windows.
    pub program: String,
    /// Grouped by an AppUserModelID the window or package sets, not by the program path.
    pub explicit_id: bool,
    pub name: String,
    /// In the order they opened, so previews and menus list them in a stable order.
    pub windows: Vec<AppWindow>,
    /// The same windows front to back (most recently used first), for activation.
    pub recent: Vec<isize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Desktop {
    pub apps: Vec<RunningApp>,
    /// Windows asking for attention (FlashWindowEx), until they are activated.
    pub flashing: Vec<isize>,
    /// Key of the app whose window was last in front (the dock itself excluded).
    pub active_key: String,
    /// The window in front itself (0 for none).
    pub active_hwnd: isize,
    /// With docks on the other displays (dock/secondary.rs): the apps of every display, where
    /// `apps` keeps to the main display because Windows shows buttons only where the window is.
    /// Empty without those docks.
    pub everywhere: Vec<RunningApp>,
}

/// The apps the docks on the other displays pick theirs from.
pub fn apps_everywhere(d: &Desktop) -> &[RunningApp] {
    if d.everywhere.is_empty() {
        &d.apps
    } else {
        &d.everywhere
    }
}

/// Docks on the other displays are on: the list keeps every display.
fn every_display() -> bool {
    crate::config::get(|c| c.secondary_docks)
}

#[derive(Default)]
struct State {
    last_foreground: Option<isize>,
    app_order: Vec<String>,
    signature: String,
    first_seen: HashMap<isize, u64>,
    key_of: HashMap<isize, String>,
    last_listed: HashMap<isize, TopWindow>,
    saved_order: HashMap<String, u64>,
    seen_counter: u64,
    save_timer: Option<rt::TimerId>,
    app_id_cache: HashMap<isize, String>,
    package_cache: HashMap<u32, String>,
    window_id_cache: HashMap<isize, String>,
    closing: HashSet<isize>,
    refresh_timer: Option<rt::TimerId>,
    loaded: bool,
}

thread_local! {
    pub static DESKTOP: Store<Desktop> = Store::default();
    static S: RefCell<State> = RefCell::new(State::default());
    static STARTED: Cell<bool> = const { Cell::new(false) };
}

pub fn desktop() -> Desktop {
    DESKTOP.with(|d| d.get().clone())
}

fn order_file() -> std::path::PathBuf {
    config_dir().join("window-order.json")
}

/// The order of the windows inside each app, kept across dock restarts, keyed by window and process.
fn ensure_loaded() {
    S.with(|s| {
        let mut s = s.borrow_mut();
        if s.loaded {
            return;
        }
        s.loaded = true;
        s.last_foreground = foreground_window().map(key);
        if let Ok(text) = std::fs::read_to_string(order_file())
            && let Ok(list) = serde_json::from_str::<Vec<(String, u64)>>(&text)
        {
            s.saved_order = list.into_iter().collect();
        }
        // After every saved place, so a new window always comes after them.
        s.seen_counter = s.saved_order.values().copied().max().map_or(0, |m| m + 1);
    });
}

fn save_order(windows: &[TopWindow]) {
    let list: Vec<(String, u64)> = S.with(|s| {
        windows
            .iter()
            .filter_map(|w| {
                s.borrow()
                    .first_seen
                    .get(&w.hwnd)
                    .map(|n| (format!("{}:{}", w.hwnd, w.pid), *n))
            })
            .collect()
    });
    S.with(|s| {
        if let Some(t) = s.borrow_mut().save_timer.take() {
            rt::clear(t);
        }
    });
    let t = rt::set_timeout(2000, move || {
        S.with(|s| s.borrow_mut().save_timer = None);
        if let Err(error) = std::fs::create_dir_all(config_dir())
            .and_then(|_| std::fs::write(order_file(), serde_json::to_string(&list).unwrap_or_default()))
        {
            elog!("[windows] window order {error}");
        }
    });
    S.with(|s| s.borrow_mut().save_timer = Some(t));
}

/// The taskbar's key for an AppUserModelID.
pub fn app_id_key(id: &str) -> String {
    format!("shell:appsfolder\\{id}").to_lowercase()
}

/// The app a window belongs to, as the taskbar resolves it: the window's own AppUserModelID
/// (browser profiles, web apps, the Store frame), then its process's package, then the exe path.
fn identity_of(hwnd: isize, exe: &str, pid: u32) -> (String, String, bool) {
    if exe.to_ascii_lowercase().ends_with("\\applicationframehost.exe") {
        // The frame's own AppUserModelID first: it is there even while the app is minimized.
        let cached = S.with(|s| s.borrow().app_id_cache.get(&hwnd).cloned());
        let id = cached.unwrap_or_else(|| {
            let h = from_key(hwnd);
            let id = Some(window_app_id(h))
                .filter(|i| !i.is_empty())
                .unwrap_or_else(|| store_app_id(h));
            if !id.is_empty() {
                S.with(|s| s.borrow_mut().app_id_cache.insert(hwnd, id.clone()));
            }
            id
        });
        return if id.is_empty() {
            (exe.to_lowercase(), exe.to_string(), false)
        } else {
            (app_id_key(&id), format!("shell:AppsFolder\\{id}"), true)
        };
    }
    let packaged = S
        .with(|s| s.borrow().package_cache.get(&pid).cloned())
        .unwrap_or_else(|| {
            let p = packaged_app_id(pid);
            S.with(|s| s.borrow_mut().package_cache.insert(pid, p.clone()));
            p
        });
    let own = S
        .with(|s| s.borrow().window_id_cache.get(&hwnd).cloned())
        .unwrap_or_else(|| {
            // Not for the dock's own windows: the property store asks the window's thread, this one.
            let id = if pid == std::process::id() {
                String::new()
            } else {
                window_app_id(from_key(hwnd))
            };
            S.with(|s| s.borrow_mut().window_id_cache.insert(hwnd, id.clone()));
            id
        });
    let id = if own.is_empty() { packaged.clone() } else { own };
    if id.is_empty() {
        return (exe.to_lowercase(), exe.to_string(), false);
    }
    // A packaged app shows its package entry (name, logo); a Win32 app keeps its exe for the icon.
    (
        app_id_key(&id),
        if packaged.is_empty() {
            exe.to_string()
        } else {
            format!("shell:AppsFolder\\{packaged}")
        },
        true,
    )
}

/// The program's name as the taskbar shows it (its FileDescription); the file name without one.
pub fn pretty_name(exe: &str) -> String {
    if exe.to_ascii_lowercase().ends_with(".exe") {
        let d = file_description(exe);
        if !d.is_empty() {
            return d;
        }
    }
    let base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let lower = base.to_ascii_lowercase();
    let raw = if lower.ends_with(".exe") || lower.ends_with(".lnk") {
        &base[..base.len() - 4]
    } else {
        base
    };
    let mut c = raw.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// HSHELL_WINDOWDESTROYED: the button goes at once, as on the taskbar.
pub fn window_gone(hwnd: isize) {
    S.with(|s| s.borrow_mut().closing.insert(hwnd));
    schedule_refresh();
}

/// HSHELL_WINDOWCREATED: a hidden window shown again gets its button back.
pub fn window_shown(hwnd: isize) {
    S.with(|s| s.borrow_mut().closing.remove(&hwnd));
    schedule_refresh();
}

/// Whether a window is on the primary display (at the virtual screen's origin), where Explorer
/// keeps its main taskbar and the dock stands in for it.
fn on_primary_display(hwnd: isize) -> bool {
    let (m, _) = monitor_of(from_key(hwnd));
    m.left == 0 && m.top == 0
}

/// The window whose taskbar button stands for `hwnd`: itself, or the first owner up its chain that has one.
fn button_of(hwnd: Option<isize>, listed: impl Fn(isize) -> bool) -> Option<isize> {
    let mut h = hwnd;
    for _ in 0..8 {
        let cur = h?;
        if listed(cur) {
            return Some(cur);
        }
        h = owner_of(from_key(cur)).map(key);
    }
    None
}

pub fn refresh_windows() {
    ensure_loaded();
    let all_desktops = taskbar_prefs::with(|p| p.all_desktops);
    let mut all = list_taskbar_windows(all_desktops);
    // A window already on the dock keeps its button while its title is empty for a moment.
    let seen: HashSet<isize> = all.iter().map(|w| w.hwnd).collect();
    let lingering: Vec<TopWindow> = S.with(|s| {
        s.borrow()
            .last_listed
            .iter()
            .filter(|(h, _)| {
                !seen.contains(h) && is_window_visible(from_key(**h)) && !cloaked_off(from_key(**h), all_desktops)
            })
            .map(|(h, info)| TopWindow {
                minimized: is_minimized(from_key(*h)),
                ..info.clone()
            })
            .collect()
    });
    all.extend(lingering);
    let listed: HashSet<isize> = all.iter().map(|w| w.hwnd).collect();
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.last_listed = all.iter().map(|w| (w.hwnd, w.clone())).collect();
        s.closing.retain(|h| listed.contains(h));
    });
    let own_display = buttons_on_own_display_only();
    let everywhere_too = every_display();
    let closing: HashSet<isize> = S.with(|s| s.borrow().closing.clone());
    let windows: Vec<TopWindow> = all
        .into_iter()
        .filter(|w| !closing.contains(&w.hwnd) && (everywhere_too || !own_display || on_primary_display(w.hwnd)))
        .collect();
    let mut groups: Vec<RunningApp> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // The app in front owns the last non-dock foreground window; the desktop leaves none active.
    let mut active_key = String::new();
    let mut active_hwnd = 0isize;
    let last_fg = S.with(|s| s.borrow().last_foreground);
    let front = button_of(last_fg, |h| windows.iter().any(|w| w.hwnd == h));
    for w in &windows {
        if w.exe.is_empty() {
            continue;
        }
        let program = w.exe.to_lowercase();
        let (key, exe, explicit) = identity_of(w.hwnd, &w.exe, w.pid);
        let gi = *index.entry(key.clone()).or_insert_with(|| {
            let name = if exe.starts_with("shell:") {
                w.title.clone()
            } else {
                pretty_name(&exe)
            };
            groups.push(RunningApp {
                key: key.clone(),
                exe,
                program,
                explicit_id: explicit,
                name,
                windows: Vec::new(),
                recent: Vec::new(),
            });
            groups.len() - 1
        });
        S.with(|s| {
            let mut s = s.borrow_mut();
            if !s.first_seen.contains_key(&w.hwnd) {
                let saved = s.saved_order.get(&format!("{}:{}", w.hwnd, w.pid)).copied();
                let n = saved.unwrap_or_else(|| {
                    let n = s.seen_counter;
                    s.seen_counter += 1;
                    n
                });
                s.first_seen.insert(w.hwnd, n);
            }
            s.key_of.insert(w.hwnd, key.clone());
        });
        let g = &mut groups[gi];
        g.windows.push(AppWindow {
            hwnd: w.hwnd,
            title: w.title.clone(),
            minimized: w.minimized,
        });
        g.recent.push(w.hwnd);
        if front == Some(w.hwnd) && !w.minimized {
            active_key = key;
            active_hwnd = w.hwnd;
        }
    }
    let alive: HashSet<isize> = windows.iter().map(|w| w.hwnd).collect();
    let pids: HashSet<u32> = windows.iter().map(|w| w.pid).collect();
    S.with(|s| {
        let mut s = s.borrow_mut();
        // A window still on screen but briefly off the list keeps its place and its app's.
        let gone: Vec<isize> = s
            .first_seen
            .keys()
            .copied()
            .filter(|h| !alive.contains(h) && !is_window_visible(from_key(*h)))
            .collect();
        for h in gone {
            s.first_seen.remove(&h);
            s.key_of.remove(&h);
        }
        s.app_id_cache.retain(|h, _| alive.contains(h));
        s.window_id_cache.retain(|h, _| alive.contains(h));
        s.package_cache.retain(|p, _| pids.contains(p));
    });
    DESKTOP.with(|d| {
        if d.get().flashing.iter().any(|h| !alive.contains(h)) {
            d.update(|d| d.flashing.retain(|h| alive.contains(h)));
        }
    });
    let first_seen = S.with(|s| s.borrow().first_seen.clone());
    for g in &mut groups {
        g.windows
            .sort_by_key(|w| first_seen.get(&w.hwnd).copied().unwrap_or(u64::MAX));
    }
    // At start the apps already open take the places Explorer's own buttons have, not the z-order.
    // Ranked before borrowing the state: the UIA read is a blocking cross-process COM call.
    let starting = !groups.is_empty()
        && S.with(|s| {
            let s = s.borrow();
            let lingering: HashSet<&String> = s.key_of.values().collect();
            !s.app_order
                .iter()
                .any(|k| index.contains_key(k) || lingering.contains(k))
        });
    let ranks: Option<HashMap<String, usize>> = starting
        .then(crate::services::explorer_buttons::explorer_button_rank)
        .flatten()
        .map(|rank| groups.iter().map(|g| (g.key.clone(), rank(&g.exe))).collect());
    let apps = S.with(|s| {
        let mut s = s.borrow_mut();
        let lingering: HashSet<String> = s.key_of.values().cloned().collect();
        let has = |k: &String| index.contains_key(k);
        s.app_order.retain(|k| has(k) || lingering.contains(k));
        if s.app_order.is_empty()
            && let Some(ranks) = &ranks
        {
            let mut keys: Vec<&String> = groups.iter().map(|g| &g.key).collect();
            keys.sort_by_key(|k| ranks.get(*k).copied().unwrap_or(usize::MAX));
            s.app_order = keys.into_iter().cloned().collect();
        }
        for g in &groups {
            if !s.app_order.contains(&g.key) {
                s.app_order.push(g.key.clone());
            }
        }
        s.app_order
            .iter()
            .filter_map(|k| index.get(k).map(|&i| groups[i].clone()))
            .collect::<Vec<_>>()
    });
    // With docks on the other displays, the main dock still keeps to its own where Windows says so.
    let (apps, everywhere) = if everywhere_too {
        let main = if own_display {
            if active_hwnd != 0 && !on_primary_display(active_hwnd) {
                active_key.clear();
            }
            on_main_display(&apps)
        } else {
            apps.clone()
        };
        (main, apps)
    } else {
        (apps, Vec::new())
    };
    // A window moved to another display changes what those docks show.
    let display_of = |h: isize| {
        if everywhere_too {
            let (m, _) = monitor_of(from_key(h));
            format!("@{},{}", m.left, m.top)
        } else {
            String::new()
        }
    };
    // Only touch the store when something visible changed, so idle refreshes paint nothing.
    let listed: &[RunningApp] = if everywhere.is_empty() { &apps } else { &everywhere };
    let next = format!(
        "{}#{active_key}#{active_hwnd}",
        listed
            .iter()
            .map(|a| format!(
                "{}:{}:{}",
                a.key,
                a.windows
                    .iter()
                    .map(|w| format!(
                        "{}{}{}{}",
                        w.hwnd,
                        display_of(w.hwnd),
                        if w.minimized { "m" } else { "" },
                        w.title
                    ))
                    .collect::<Vec<_>>()
                    .join(","),
                a.recent.iter().map(|h| h.to_string()).collect::<Vec<_>>().join(",")
            ))
            .collect::<Vec<_>>()
            .join("|")
    );
    let changed = S.with(|s| {
        let mut s = s.borrow_mut();
        if s.signature == next {
            return false;
        }
        s.signature = next;
        true
    });
    if changed {
        save_order(&windows);
        DESKTOP.with(|d| {
            d.update(|d| {
                d.apps = apps;
                d.everywhere = everywhere;
                d.active_key = active_key;
                d.active_hwnd = active_hwnd;
            })
        });
    }
}

/// The apps with their windows on the main display only (the others' dropped).
fn on_main_display(apps: &[RunningApp]) -> Vec<RunningApp> {
    apps.iter()
        .filter_map(|a| {
            let mut a = a.clone();
            a.windows.retain(|w| on_primary_display(w.hwnd));
            a.recent.retain(|h| on_primary_display(*h));
            (!a.windows.is_empty()).then_some(a)
        })
        .collect()
}

/// The list follows the shell's own signals (the shell sink in app.rs): acquiring it reads the list
/// once and relists on taskbar setting changes; nothing is polled. Returns the release function.
pub fn windows_poller() -> Unsub {
    refresh_windows();
    // With buttons only on the window's own display, a window moved to another display leaves.
    let moved = on_shell_event(|e| {
        if matches!(e, ShellEvent::Moved { .. }) && (buttons_on_own_display_only() || every_display()) {
            schedule_refresh();
        }
    });
    let prefs = on_taskbar_prefs_change(schedule_refresh);
    Box::new(move || {
        moved();
        prefs();
    })
}

/// Coalesces bursts of shell events (a window opening fires several) into one refresh.
pub fn schedule_refresh() {
    S.with(|s| {
        if let Some(t) = s.borrow_mut().refresh_timer.take() {
            rt::clear(t);
        }
    });
    let t = rt::set_timeout(30, || {
        S.with(|s| s.borrow_mut().refresh_timer = None);
        refresh_windows();
    });
    S.with(|s| s.borrow_mut().refresh_timer = Some(t));
}

/// An app called FlashWindowEx: its icon asks for attention until the window is activated.
pub fn mark_flashing(hwnd: isize) {
    DESKTOP.with(|d| {
        if !d.get().flashing.contains(&hwnd) {
            d.update(|d| d.flashing.push(hwnd));
        }
    });
}

pub fn clear_flashing(hwnd: isize) {
    DESKTOP.with(|d| {
        if d.get().flashing.contains(&hwnd) {
            d.update(|d| d.flashing.retain(|h| *h != hwnd));
        }
    });
}

/// Other apps' windows, and this app's own taskbar windows (settings); not the dock or its popups.
fn counts_as_app(hwnd: isize) -> bool {
    window_pid(from_key(hwnd)) != std::process::id()
        || desktop().apps.iter().any(|a| a.windows.iter().any(|w| w.hwnd == hwnd))
}

fn note_live_foreground() {
    if let Some(fg) = foreground_window().map(key)
        && counts_as_app(fg)
    {
        S.with(|s| s.borrow_mut().last_foreground = Some(fg));
    }
}

fn set_last(h: Option<isize>) {
    S.with(|s| s.borrow_mut().last_foreground = h);
}

fn later_refresh(ms: u64) {
    rt::set_timeout(ms, refresh_windows);
}

/// Starts a program, a pinned shortcut, a document or a URI with ShellExecute, as the taskbar
/// does; a bare program starts in its own folder.
pub fn launch(path: &str) {
    crate::native::shell::launch(path);
}

fn find(key_: &str) -> Option<RunningApp> {
    desktop().apps.into_iter().find(|a| a.key == key_)
}

/// Taskbar click: open, bring forward, or minimize, as Windows does.
pub fn activate_app(key_: &str, launch_path: Option<&str>) {
    // Decide on the live state, not on the last refresh or a foreground event still on its way.
    note_live_foreground();
    refresh_windows();
    let Some(app) = find(key_).filter(|a| !a.windows.is_empty()) else {
        if let Some(p) = launch_path {
            launch(p);
        }
        return;
    };
    // The app in front hides on click, any other app comes forward. A dialog in front counts for
    // the window that owns it.
    let last = S.with(|s| s.borrow().last_foreground);
    let front = button_of(last, |h| app.windows.iter().any(|w| w.hwnd == h));
    let in_front = app.windows.iter().any(|w| Some(w.hwnd) == front && !w.minimized);
    if in_front {
        for w in &app.windows {
            if !w.minimized {
                minimize_window(from_key(w.hwnd));
            }
        }
        set_last(None);
        activate_next(&app);
    } else {
        // The most recently used window comes forward (restored if it was minimized).
        let minimized: HashSet<isize> = app.windows.iter().filter(|w| w.minimized).map(|w| w.hwnd).collect();
        let target = app
            .recent
            .iter()
            .copied()
            .find(|h| !minimized.contains(h))
            .or(app.recent.first().copied());
        if let Some(t) = target {
            activate_window(from_key(t));
            // Known at once: a quick second click minimizes it.
            set_last(Some(t));
        }
    }
    later_refresh(120);
}

/// After the app in front is minimized, the window under it takes the keyboard, as when the
/// taskbar minimizes it; the desktop when no window is left.
fn activate_next(app: &RunningApp) {
    let mine: HashSet<isize> = app.windows.iter().map(|w| w.hwnd).collect();
    let next = list_taskbar_windows(false)
        .into_iter()
        .find(|w| !mine.contains(&w.hwnd) && !w.minimized && w.pid != std::process::id());
    match next {
        Some(n) => {
            activate_window(from_key(n.hwnd));
            set_last(Some(n.hwnd));
        }
        None => activate_desktop(),
    }
}

/// A foreground change reported by the shell; the dock's own windows do not count.
pub fn note_foreground(hwnd: isize) {
    if counts_as_app(hwnd) {
        set_last(Some(hwnd));
    }
}

/// The last window in front that is not one of the dock's own.
pub fn foreground_app() -> Option<HWND> {
    S.with(|s| s.borrow().last_foreground).map(from_key)
}

pub fn focus_window(hwnd: isize) {
    activate_window(from_key(hwnd));
    set_last(Some(hwnd));
    later_refresh(120);
}

pub fn open_file_location(path: &str) {
    if !show_in_folder(path) {
        elog!("[windows] could not open the location of {path}");
    }
}

/// "Zakończ zadanie": ends the processes behind the app's windows at once, as the taskbar does
/// with End task on. File Explorer windows are left alone: their process is the shell itself.
pub fn end_task(key_: &str) {
    let Some(app) = find(key_) else { return };
    let pids: HashSet<u32> = app.windows.iter().map(|w| app_process_of(from_key(w.hwnd))).collect();
    for pid in pids {
        if pid == 0 || pid == std::process::id() || exe_path_of(pid).to_ascii_lowercase().ends_with("\\explorer.exe") {
            continue;
        }
        if !terminate_process(pid) {
            elog!("[windows] could not end process {pid}");
        }
    }
    later_refresh(300);
}

pub fn close_app(key_: &str) {
    if let Some(app) = find(key_) {
        for w in &app.windows {
            close_window(from_key(w.hwnd));
        }
    }
    later_refresh(400);
}

/// A click on one window's own button (the taskbar set to never combine).
pub fn activate_window_button(hwnd: isize) {
    note_live_foreground();
    refresh_windows();
    let Some(app) = desktop()
        .apps
        .into_iter()
        .find(|a| a.windows.iter().any(|w| w.hwnd == hwnd))
    else {
        return;
    };
    let Some(win) = app.windows.iter().find(|w| w.hwnd == hwnd).cloned() else {
        return;
    };
    let last = S.with(|s| s.borrow().last_foreground);
    if button_of(last, |h| h == hwnd) == Some(hwnd) && !win.minimized {
        minimize_window(from_key(hwnd));
        set_last(None);
        activate_next(&RunningApp {
            windows: vec![win],
            recent: vec![hwnd],
            ..app
        });
    } else {
        activate_window(from_key(hwnd));
        set_last(Some(hwnd));
    }
    later_refresh(120);
}

/// Ctrl+Shift+click: the pinned shortcut or program started with the shell's "runas" verb.
pub fn launch_as_admin(path: &str) {
    let lower = path.to_ascii_lowercase();
    let dir = (lower.len() > 3 && lower.as_bytes()[1] == b':' && lower.ends_with(".exe"))
        .then(|| {
            std::path::Path::new(path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .flatten();
    if !open_uri(path, dir.as_deref(), "runas") {
        elog!("[windows] could not open as administrator {path}");
    }
}

/// Ctrl+click: the app's windows take turns in front, in the button's order; nothing open: it starts.
pub fn cycle_app(key_: &str, launch_path: Option<&str>) {
    note_live_foreground();
    refresh_windows();
    let Some(app) = find(key_).filter(|a| !a.windows.is_empty()) else {
        if let Some(p) = launch_path {
            launch(p);
        }
        return;
    };
    let last = S.with(|s| s.borrow().last_foreground);
    let front = button_of(last, |h| app.windows.iter().any(|w| w.hwnd == h));
    let index = app.windows.iter().position(|w| Some(w.hwnd) == front && !w.minimized);
    let target = match index {
        None => app.recent.first().copied().unwrap_or(app.windows[0].hwnd),
        Some(i) => app.windows[(i + 1) % app.windows.len()].hwnd,
    };
    activate_window(from_key(target));
    set_last(Some(target));
    later_refresh(120);
}

/// Shift+right-click on a one-window button: that window's own system menu at the pointer.
pub fn show_window_system_menu(key_: &str, x: i32, y: i32) -> bool {
    let Some(app) = find(key_) else { return false };
    if app.windows.len() != 1 {
        return false;
    }
    let hwnd = app.windows[0].hwnd;
    set_last(Some(hwnd));
    popup_system_menu(from_key(hwnd), x, y)
}

/// The group menu's "Przywróć wszystkie okna".
pub fn restore_app(key_: &str) {
    for w in find(key_).map(|a| a.windows).unwrap_or_default() {
        if w.minimized {
            sys_command(from_key(w.hwnd), SC_RESTORE);
        }
    }
    later_refresh(120);
}

/// The group menu's "Minimalizuj wszystkie okna".
pub fn minimize_app(key_: &str) {
    for w in find(key_).map(|a| a.windows).unwrap_or_default() {
        if !w.minimized {
            minimize_window(from_key(w.hwnd));
        }
    }
    later_refresh(120);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_keys() {
        assert_eq!(
            app_id_key("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            "shell:appsfolder\\microsoft.windowscalculator_8wekyb3d8bbwe!app"
        );
        assert_eq!(pretty_name("C:\\x\\foo.lnk"), "Foo");
        assert!(
            !pretty_name(&format!(
                "{}\\System32\\notepad.exe",
                std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())
            ))
            .is_empty()
        );
    }
}
