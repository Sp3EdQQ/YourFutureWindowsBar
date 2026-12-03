//! Port of the dock half of `src/main.tsx`: opens the dock window, attaches its native side,
//! follows the shell events and the settings, puts its icon in the notification area, and closes
//! cleanly.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::config::{self, DockMode};
use crate::dock::view::{DOCK_TITLE, dock_view};
use crate::dock::{self, set_dock_ui};
use crate::menu::{Menu, MenuItem, glyph, show_dock_menu};
use crate::native::dock_window::Bar;
use crate::native::dock_window::{DockWindow, DockWindowOptions, Mode};
use crate::native::shell_events::{ShellEvent, hshell, on_shell_event, start_shell_events};
use crate::native::win32::explorer_tray;
use crate::rt;
use crate::services::taskbar_prefs::{self, Edge, dock_align, dock_edge, dock_vertical};
use crate::services::windows;
use crate::theme::ui;
use crate::ui::window::{Window, WindowOptions, open};
use crate::widgets::magnify::set_dock_room_screen;

thread_local! {
    static DOCK: RefCell<Option<DockWindow>> = const { RefCell::new(None) };
    static PENDING: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
    static ENTRANCE: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
    static CLOSING: Cell<bool> = const { Cell::new(false) };
    static MOVE_TIMER: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
    static MOVE_PENDING: Cell<bool> = const { Cell::new(false) };
    static SETTLE: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
}

fn dock_window() -> Option<DockWindow> {
    DOCK.with(|d| d.borrow().clone())
}

/// The dock and, while it is on, the second bar: full screen hides them both.
fn bars() -> Vec<DockWindow> {
    dock_window().into_iter().chain(DockWindow::second()).collect()
}

/// The dock shows itself once its size and place stop changing at start, 1.5 s at most.
fn settle_entrance() {
    if dock::dock_ui().shown || dock_window().is_none() {
        return;
    }
    ENTRANCE.with(rt::clear_slot);
    let t = rt::set_timeout(160, || set_dock_ui(|u| u.shown = true));
    ENTRANCE.with(|e| e.set(Some(t)));
}

/// A floating dock over a reserved strip painted in the colour of the app in front.
fn strip_follows_app() -> bool {
    config::get(|c| c.mode == DockMode::Floating && c.reserves_space() && c.strip_follows_app)
}

/// Covers the 1–2 px frame line of the app above the strip.
pub fn strip_overlap() -> f32 {
    if strip_follows_app() && dock_edge() == Edge::Bottom {
        2.0
    } else {
        0.0
    }
}

pub(crate) fn native_options() -> DockWindowOptions {
    let c = config::snapshot();
    DockWindowOptions {
        mode: if c.mode == DockMode::Full {
            Mode::Full
        } else {
            Mode::Floating
        },
        align: dock_align(),
        reserve_space: c.reserves_space(),
        bottom_margin: c.bottom_margin as f32,
        bar_height: ui::dock::height() as f32,
        rows: if c.two_rows { 2 } else { 1 },
        strip_overlap: strip_overlap(),
        edge: dock_edge(),
        windows_edge: taskbar_prefs::with(|p| p.edge),
    }
}

/// Closes the dock (the menu's "Wyloguj się", `--quit`): the exit handlers give the taskbar back.
pub fn quit() {
    CLOSING.with(|c| c.set(true));
    rt::quit(0);
}

/// Started again by a launch that reached a closing dock: told to wait for this one to end.
fn relaunch(args: &[String]) {
    let exe = std::env::current_exe()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut cmd: Vec<String> = vec![exe];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a == "--after" {
            skip = true;
            continue;
        }
        cmd.push(a.clone());
    }
    cmd.push("--after".into());
    cmd.push(std::process::id().to_string());
    let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
    crate::runtime::proc::run(&refs);
}

fn open_gallery() {
    crate::gallery::open_gallery(crate::gallery::Page::Widgets);
}

fn open_settings() {
    crate::gallery::open_gallery(crate::gallery::Page::Settings);
}

/// Right-click on the bar itself (the dock or the second bar), outside any widget.
pub(crate) fn open_bar_menu() {
    let full = config::get(|c| c.mode == DockMode::Full);
    let preview = config::get(|c| c.hover_preview);
    let (two_rows, second_bar) = config::get(|c| (c.two_rows, c.second_bar));
    let focus = crate::focus::on();
    // The profiles, the one in use checked (opentaskbar's dock menu lists them too).
    let (profiles, active) = config::get(|c| (c.profiles.clone(), c.active_profile.clone()));
    let profile_items: Vec<MenuItem> = profiles
        .iter()
        .map(|p| {
            let id = p.id.clone();
            MenuItem::new(&crate::profiles::shown_name(p), move || crate::profiles::switch_to(&id))
                .icon(if p.id == active { "check" } else { glyph::PERSON })
        })
        .collect();
    let subtitle = profiles
        .iter()
        .find(|p| p.id == active)
        .map(|p| format!("Profil: {}", crate::profiles::shown_name(p)))
        .unwrap_or_else(|| if full { "Cały pasek" } else { "Pływający dock" }.into());
    let mut sections = vec![vec![
        MenuItem::new("Ustawienia paska…", open_settings).icon("settings"),
        MenuItem::new("Widżety…", open_gallery).icon(glyph::GRID),
    ]];
    if profile_items.len() > 1 {
        sections.push(profile_items);
    }
    show_dock_menu(Menu {
        title: "WindowsBar".into(),
        subtitle,
        sections: [
            sections,
            vec![
                vec![
                    MenuItem::new(
                        if full {
                            "Użyj pływającego docka"
                        } else {
                            "Użyj całego paska"
                        },
                        move || {
                            config::update(|c| c.mode = if full { DockMode::Floating } else { DockMode::Full });
                            config::save_config();
                        },
                    )
                    .icon(glyph::BAR),
                    MenuItem::new(
                        if two_rows {
                            "Wyłącz drugie piętro"
                        } else {
                            "Włącz drugie piętro"
                        },
                        move || {
                            config::update(|c| c.two_rows = !two_rows);
                            config::save_config();
                        },
                    )
                    .icon(if two_rows { "check" } else { glyph::BAR }),
                    MenuItem::new(
                        if second_bar {
                            "Wyłącz drugi pasek"
                        } else {
                            "Włącz drugi pasek"
                        },
                        move || {
                            config::update(|c| c.second_bar = !second_bar);
                            config::save_config();
                        },
                    )
                    .icon(if second_bar { "check" } else { glyph::BAR }),
                    MenuItem::new(
                        if focus {
                            "Wyłącz tryb skupienia"
                        } else {
                            "Włącz tryb skupienia"
                        },
                        crate::focus::toggle,
                    )
                    .icon(if focus { "check" } else { glyph::FOCUS }),
                    MenuItem::new(
                        if preview {
                            "Wyłącz podglądy okien"
                        } else {
                            "Włącz podglądy okien"
                        },
                        move || {
                            config::update(|c| c.hover_preview = !preview);
                            config::save_config();
                        },
                    )
                    .icon(glyph::EYE),
                ],
                vec![
                    MenuItem::new("Ustawienia paska zadań Windows", || {
                        crate::native::shell::launch("ms-settings:taskbar")
                    })
                    .icon("settings"),
                    MenuItem::new("Menedżer zadań", || crate::native::shell::launch("taskmgr.exe"))
                        .icon(glyph::ACTIVITY),
                ],
                vec![MenuItem::new("Zamknij WindowsBar", quit).icon("x").danger()],
            ],
        ]
        .concat(),
        ..Default::default()
    });
}

/// The foreground window's moves, coalesced: at most one check per 50 ms, always one after the
/// last move, and one more 300 ms after they settle (an app may drop its title bar after moving).
fn on_foreground_moved() {
    SETTLE.with(rt::clear_slot);
    let t = rt::set_timeout(300, || {
        for d in bars() {
            d.check_fullscreen();
        }
    });
    SETTLE.with(|s| s.set(Some(t)));
    if MOVE_TIMER.with(|m| m.get().is_some()) {
        MOVE_PENDING.with(|p| p.set(true));
        return;
    }
    for d in bars() {
        d.check_fullscreen();
    }
    let t = rt::set_timeout(50, || {
        MOVE_TIMER.with(|m| m.set(None));
        if MOVE_PENDING.with(|p| p.replace(false)) {
            on_foreground_moved();
        }
    });
    MOVE_TIMER.with(|m| m.set(Some(t)));
}

/// Shell events: full-screen notices, window lifecycle, attention requests. No polling.
fn on_event(e: &ShellEvent) {
    let check = || {
        for d in bars() {
            d.check_fullscreen();
        }
    };
    match e {
        ShellEvent::Fullscreen { on } => {
            for d in bars() {
                d.set_shell_fullscreen(*on);
            }
        }
        ShellEvent::Moved { .. } => on_foreground_moved(),
        ShellEvent::Foreground { hwnd } => {
            check();
            windows::note_foreground(*hwnd);
            windows::clear_flashing(*hwnd);
            windows::schedule_refresh();
        }
        ShellEvent::WindowState { .. } => windows::schedule_refresh(),
        ShellEvent::Shell { code, hwnd } => match *code {
            hshell::FLASH => windows::mark_flashing(*hwnd),
            hshell::WINDOWACTIVATED | hshell::RUDEAPPACTIVATED => {
                windows::clear_flashing(*hwnd);
                check();
                windows::schedule_refresh();
            }
            hshell::WINDOWCREATED => windows::window_shown(*hwnd),
            hshell::WINDOWDESTROYED => windows::window_gone(*hwnd),
            hshell::REDRAW => windows::schedule_refresh(),
            _ => {}
        },
        _ => {}
    }
}

/// The logical length of the dock's edge of its monitor: the room the dock may take.
fn follow_screen(window: &Window) {
    let s = window.screen();
    let len = if dock_vertical() { s.height } else { s.width } as f32 / s.scale;
    if len > 0.0 {
        set_dock_room_screen(len);
    }
}

fn attach(window: Window) {
    let dock = DockWindow::attach(window.clone(), native_options());
    DOCK.with(|d| *d.borrow_mut() = Some(dock.clone()));
    follow_screen(&window);
    if let Some((w, h)) = PENDING.with(Cell::take) {
        dock.set_content_size(w, h);
    }
    settle_entrance();
    // Created hidden now, so right-clicks open it without delay.
    crate::menu::init_dock_menu();
    crate::menu::init_window_preview();
    crate::menu::init_hover_tip();
    crate::menu::media_flyout::init_media_flyout();
    crate::menu::start_menu::init_start_menu();
    crate::menu::drag_ghost::init_drag_ghost();
    crate::menu::init_widget_peek();
    rt::set_timeout(1500, || set_dock_ui(|u| u.shown = true));
    crate::native::auto_hide::start();
    crate::dock::secondary::start();
    // The second bar of widgets, along the opposite edge, when it is on.
    crate::dock::opposite::sync();
    // The dock's own icon in the notification area (the original's app.tray). Its updater is not
    // ported, so the menu has no "check for updates".
    crate::native::tray_icon::show_tray_icon(
        "WindowsBar",
        open_gallery,
        vec![
            Some(("Ustawienia…".into(), Rc::new(open_settings))),
            Some(("Widżety…".into(), Rc::new(open_gallery))),
            Some(("Tryb skupienia".into(), Rc::new(crate::focus::toggle))),
            None,
            Some(("Zakończ".into(), Rc::new(quit))),
        ],
    );
    crate::services::app_color::watch_app_color(DockWindow::handle, strip_follows_app, || {
        crate::menu::window_preview::preview_open()
            || crate::menu::dock_menu::menu_open()
            || crate::menu::media_flyout::media_flyout_open()
            || crate::menu::system_flyout::system_flyout_open()
            || crate::menu::start_menu::start_menu_open()
    });
    // Settings changed in the gallery or in Windows apply to the native window right away.
    let applied = Rc::new(RefCell::new(native_options()));
    let apply = {
        let applied = applied.clone();
        move || {
            let next = native_options();
            if *applied.borrow() == next {
                return;
            }
            *applied.borrow_mut() = next;
            if let Some(d) = dock_window() {
                d.update(next);
            }
        }
    };
    let apply = Rc::new(apply);
    let a = apply.clone();
    let w = window.clone();
    std::mem::forget(config::on_config_saved(move || {
        a();
        crate::dock::opposite::sync();
        // The dock's own edge may turn the room along it from the screen's width to its height.
        follow_screen(&w);
    }));
    let a = apply.clone();
    let w = window.clone();
    std::mem::forget(taskbar_prefs::on_taskbar_prefs_change(move || {
        a();
        crate::dock::opposite::sync();
        // A new edge turns the room along it from the screen's width to its height or back.
        follow_screen(&w);
    }));
    let w = window.clone();
    std::mem::forget(on_shell_event(move |e| {
        if matches!(e, ShellEvent::Display) {
            follow_screen(&w);
        }
    }));
}

/// Runs the dock until it is closed; returns the exit code.
pub fn run(argv: &[String]) -> i32 {
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    crate::focus::init();
    // Windows' "Animation effects" off: nothing on the dock travels or grows.
    crate::ui::anim::follow_system_motion();
    crate::shortcuts::init();
    start_shell_events(on_event);
    // Over a full-screen app a press on the dock takes the foreground, as on Explorer's taskbar.
    crate::ui::window::set_press_activates(crate::native::dock_window::press_takes_foreground);
    taskbar_prefs::watch_taskbar_prefs();
    dock::set_gallery_opener(open_gallery);
    // The settings/widgets window is listed on the dock while it is open, like any app.
    crate::native::win32::show_own_window_on_taskbar(crate::gallery::GALLERY_TITLE);
    crate::runtime::instance::on_second_instance(|args| {
        if args.iter().any(|a| a == "--quit") {
            quit();
        } else if CLOSING.with(Cell::get) {
            relaunch(&args);
        } else {
            open_gallery();
        }
    });
    // The registry is the truth for "start with Windows" (the user may have changed it elsewhere).
    rt::spawn(
        || {
            crate::services::autostart::migrate_autostart();
            crate::services::autostart::read_autostart()
        },
        |on| {
            if config::get(|c| c.autostart) != on {
                config::update(|c| c.autostart = on);
            }
        },
    );
    let on_size = Rc::new(|w: f32, h: f32| {
        match dock_window() {
            Some(d) => d.set_content_size(w, h),
            None => PENDING.with(|p| p.set(Some((w, h)))),
        }
        settle_entrance();
    });
    let window = match open(
        WindowOptions {
            title: DOCK_TITLE.into(),
            width: 1600,
            height: 90,
            topmost: true,
            tool: true,
            // A click on the dock leaves the foreground with the app in use, as the taskbar's buttons do.
            no_activate: true,
            visible: true,
            ..Default::default()
        },
        move || dock_view(Bar::Main, on_size.clone(), Rc::new(open_bar_menu)),
    ) {
        Ok(w) => w,
        Err(error) => {
            elog!("[app] dock window: {error}");
            return 1;
        }
    };
    // Started at logon the dock can be up before Explorer's taskbar exists: wait for Explorer to
    // announce it (TaskbarCreated); 30 s at most, for a PC without Explorer's shell.
    if explorer_tray().is_some() {
        attach(window.clone());
    } else {
        let done = Rc::new(Cell::new(false));
        let d = done.clone();
        let w = window.clone();
        let off = Rc::new(RefCell::new(None::<crate::util::Unsub>));
        let o = off.clone();
        let go = Rc::new(move || {
            if d.replace(true) {
                return;
            }
            if let Some(f) = o.borrow_mut().take() {
                f();
            }
            attach(w.clone());
        });
        let g = go.clone();
        *off.borrow_mut() = Some(on_shell_event(move |e| {
            if matches!(e, ShellEvent::ExplorerRestarted) && explorer_tray().is_some() {
                g();
            }
        }));
        rt::set_timeout(30_000, move || go());
    }
    crate::gallery::open_from_args(argv);
    // Development: screenshot the dock after it settles, then quit (`WINDOWSBAR_RS_CAPTURE=out.png`).
    #[cfg(debug_assertions)]
    if let Ok(path) = std::env::var("WINDOWSBAR_RS_CAPTURE") {
        let w = window.clone();
        let wait = std::env::var("WINDOWSBAR_RS_CAPTURE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2500);
        // `WINDOWSBAR_RS_CAPTURE_MENU=out.png`: the Start button's menu too, opened without the focus.
        let menu_path = std::env::var("WINDOWSBAR_RS_CAPTURE_MENU").ok();
        // `WINDOWSBAR_RS_CAPTURE_APPMENU=<text>`: instead, the menu of the first app icon whose key holds <text>.
        let app_menu = std::env::var("WINDOWSBAR_RS_CAPTURE_APPMENU").ok();
        if let (Some(_), Some(text)) = (&menu_path, app_menu) {
            let w = window.clone();
            rt::set_timeout(wait.saturating_sub(900), move || {
                let keys = crate::services::windows::desktop().apps.into_iter().map(|a| a.key);
                let pins = crate::services::taskbar_pins::taskbar_pins()
                    .items
                    .into_iter()
                    .map(|p| p.key);
                let text = text.to_lowercase();
                if let Some(r) = keys
                    .chain(pins)
                    .filter(|k| k.contains(&text))
                    .find_map(|k| w.rect_of(&format!("app:{k}")))
                {
                    w.simulate_pointer(r.x + r.w / 2.0, r.y + r.h / 2.0);
                    w.simulate_context_menu();
                }
            });
        } else if menu_path.is_some() {
            rt::set_timeout(
                wait.saturating_sub(600),
                crate::widgets::builtin::start::show_start_menu,
            );
        }
        // `WINDOWSBAR_RS_CAPTURE_PREVIEW=out.png`: the window previews of the app with the most
        // windows, or with `WINDOWSBAR_RS_CAPTURE_PREVIEW_APP=<text>` of the first whose key holds it.
        let preview_path = std::env::var("WINDOWSBAR_RS_CAPTURE_PREVIEW").ok();
        if preview_path.is_some() {
            let w = window.clone();
            let only = std::env::var("WINDOWSBAR_RS_CAPTURE_PREVIEW_APP")
                .ok()
                .map(|t| t.to_lowercase());
            rt::set_timeout(wait.saturating_sub(1500), move || {
                let apps = crate::services::windows::desktop().apps;
                let target = apps
                    .iter()
                    .filter(|a| only.as_ref().is_none_or(|t| a.key.contains(t.as_str())))
                    .max_by_key(|a| a.windows.len())
                    .map(|a| format!("app:{}", a.key));
                if let Some(r) = target.and_then(|id| w.rect_of(&id)) {
                    w.simulate_pointer(r.x + r.w / 2.0, r.y + r.h / 2.0);
                }
            });
        }
        // `WINDOWSBAR_RS_CAPTURE_MEDIA=out.png`: the media flyout over the now-playing tile.
        let media_path = std::env::var("WINDOWSBAR_RS_CAPTURE_MEDIA").ok();
        if media_path.is_some() {
            let w = window.clone();
            rt::set_timeout(wait.saturating_sub(1200), move || {
                if let Some(r) = w.rect_of("media:media-1") {
                    w.simulate_pointer(r.x + r.w / 2.0, r.y + r.h / 2.0);
                }
            });
        }
        // `WINDOWSBAR_RS_CAPTURE_GALLERY=out.png`: the gallery window; `WINDOWSBAR_RS_GALLERY` picks
        // what it shows: `settings` (the taskbar page), or a widget id (its settings dialog).
        let gallery_path = std::env::var("WINDOWSBAR_RS_CAPTURE_GALLERY").ok();
        if gallery_path.is_some() {
            rt::set_timeout(wait.saturating_sub(2000), || {
                let what = std::env::var("WINDOWSBAR_RS_GALLERY").unwrap_or_default();
                if what == "settings" {
                    open_settings();
                } else {
                    open_gallery();
                    if !what.is_empty() {
                        crate::widgets::edit_widget_settings(Some(&what));
                    }
                }
            });
        }
        // `WINDOWSBAR_RS_CAPTURE_TIP=out.png`: the system widget's hover tip (a simulated pointer).
        let tip_path = std::env::var("WINDOWSBAR_RS_CAPTURE_TIP").ok();
        if tip_path.is_some() {
            let w = window.clone();
            rt::set_timeout(wait.saturating_sub(1200), move || {
                if let Some(r) = w.rect_of("tip:system-1") {
                    w.simulate_pointer(r.x + r.w / 2.0, r.y + r.h / 2.0);
                }
            });
        }
        rt::set_timeout(wait, move || {
            if let Err(error) = crate::snapshot::capture_window(w.hwnd(), std::path::Path::new(&path)) {
                elog!("[capture] {error}");
            }
            if let (Some(p), Some(h)) = (preview_path, crate::menu::window_preview::window_hwnd())
                && let Err(error) = crate::snapshot::capture_window(h, std::path::Path::new(&p))
            {
                elog!("[capture] {error}");
            }
            if let (Some(p), Some(h)) = (media_path, crate::menu::media_flyout::window_hwnd())
                && let Err(error) = crate::snapshot::capture_window(h, std::path::Path::new(&p))
            {
                elog!("[capture] {error}");
            }
            if let (Some(p), Some(h)) = (tip_path, crate::menu::hover_tip::window_hwnd())
                && let Err(error) = crate::snapshot::capture_window(h, std::path::Path::new(&p))
            {
                elog!("[capture] {error}");
            }
            if let (Some(p), Some(w)) = (gallery_path, crate::gallery::gallery_window())
                && let Err(error) = crate::snapshot::capture_window(w.hwnd(), std::path::Path::new(&p))
            {
                elog!("[capture] {error}");
            }
            if let (Some(p), Some(h)) = (menu_path, crate::menu::dock_menu::window_hwnd())
                && let Err(error) = crate::snapshot::capture_window(h, std::path::Path::new(&p))
            {
                elog!("[capture] {error}");
            }
            quit();
        });
    }
    rt::run()
}
