//! WindowsBar in Rust: a taskbar with widgets for Windows 11, ported function by function from the
//! TypeScript original (`C:\Apps\windows-bar`, the reference) to run natively, without a JS
//! runtime. PORTING.md tracks which file is ported.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Ported functions land before their callers do; until the dock is ported many have none yet.
#![allow(dead_code)]

#[macro_use]
mod log;
mod app;
mod backup;
mod bench;
mod config;
#[cfg(debug_assertions)]
mod devtest;
mod dock;
mod focus;
mod gallery;
mod menu;
mod native;
mod net;
mod profiles;
mod rt;
mod runtime;
mod services;
mod shortcuts;
#[cfg(debug_assertions)]
mod snapshot;
mod theme;
mod theme_packs;
mod ui;
mod util;
mod widgets;

use services::exit::exit_app;

fn main() {
    // Per-monitor DPI (v2), as Tarve's apps run: real pixels on scaled screens, no bitmap stretching.
    unsafe {
        use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| argv.iter().position(|a| a == name);

    // The watchdog the dock starts when it hides the Windows taskbar (see dock_window).
    if let Some(i) = flag("--restore-taskbar") {
        std::process::exit(native::dock_window::watchdog_main(&argv[i + 1..]));
    }

    // Command-line jobs the installer runs, then exit:
    //   --autostart on|off  the "start with Windows" entry
    if let Some(i) = flag("--autostart") {
        let on = argv.get(i + 1).map(String::as_str) != Some("off");
        services::autostart::set_autostart(on);
        exit_app(0);
    }
    // Started again by a dock that was closing when this launch reached it: wait until it is gone.
    if let Some(i) = flag("--after")
        && let Some(pid) = argv.get(i + 1).and_then(|p| p.parse().ok())
    {
        native::process_wait::wait_for_process_exit(pid, 15_000);
    }

    // A panic caught by the loop's guards is logged with where it happened (release builds have
    // no console for the default hook's message).
    std::panic::set_hook(Box::new(|info| elog!("[panic] {info}")));
    rt::init();
    config::init();
    services::poller::init();

    // Development: paint the UI engine's test scene to a PNG (`--snapshot out.png [scale]`).
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--snapshot") {
        let path = argv.get(i + 1).map(String::as_str).unwrap_or("snapshot.png");
        let scale = argv.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
        let code = match snapshot::render(std::path::Path::new(path), scale) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[snapshot] {error}");
                1
            }
        };
        exit_app(code);
    }

    // Development: the UI engine in a real window (`--demo`, or `--demo-capture out.png`).
    #[cfg(debug_assertions)]
    if flag("--demo").is_some() || flag("--demo-capture").is_some() {
        let capture = flag("--demo-capture")
            .and_then(|i| argv.get(i + 1))
            .map(std::path::Path::new);
        if let Err(error) = snapshot::demo(capture) {
            elog!("[demo] {error}");
        }
        exit_app(0);
    }

    // Development: the engine's input driven in a real window (`--engine-test`), and the gallery
    // window screenshot (`--gallery-capture out.png [settings|<widget id>]`), without a dock.
    #[cfg(debug_assertions)]
    if flag("--engine-test").is_some() {
        exit_app(devtest::engine_test());
    }
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--dock-capture") {
        let path = argv.get(i + 1).map(String::as_str).unwrap_or("dock.png");
        let edit = argv.get(i + 2).is_some_and(|a| a == "edit");
        exit_app(devtest::dock_capture(std::path::Path::new(path), edit));
    }
    // `--gallery-live out.png [settings|themes]`: the real gallery window on screen (its backdrop
    // included), screenshot after it settles; no dock.
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--gallery-live") {
        let path = argv.get(i + 1).cloned().unwrap_or_else(|| "gallery.png".into());
        let page = argv.get(i + 2).cloned().unwrap_or_default();
        exit_app(devtest::gallery_live(std::path::PathBuf::from(path), &page));
    }
    // `--hotkey-check`: registers Ctrl+Alt+Shift+F12, presses it, and says whether it arrived.
    #[cfg(debug_assertions)]
    if flag("--hotkey-check").is_some() {
        exit_app(devtest::hotkey_check());
    }
    // `--backup-check dir`: exports a backup, switches profiles, imports it back, prints each step.
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--backup-check") {
        let dir = argv.get(i + 1).map(String::as_str).unwrap_or(".");
        exit_app(devtest::backup_check(std::path::Path::new(dir)));
    }
    // `--start-menu-test`: the Start menu on screen, typed into and closed by simulated keys.
    #[cfg(debug_assertions)]
    if flag("--start-menu-test").is_some() {
        exit_app(menu::start_menu::live_test());
    }
    // `--todo-test`: the to-do panel on screen, typed into, ticked, edited and closed by keys.
    #[cfg(debug_assertions)]
    if flag("--todo-test").is_some() {
        exit_app(devtest::todo_live_test());
    }
    // `--start-apps`: what the dock's Start menu lists (shell:AppsFolder), one "name<TAB>id" a line.
    #[cfg(debug_assertions)]
    if flag("--start-apps").is_some() {
        for app in services::start_menu::to_apps(native::shell_item::apps_folder_items()) {
            println!("{}	{}", app.name, app.id);
        }
        exit_app(0);
    }
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--flyout-capture") {
        let path = argv.get(i + 1).map(String::as_str).unwrap_or("flyout.png");
        let what = argv.get(i + 2).map(String::as_str).unwrap_or("sound");
        exit_app(devtest::flyout_capture(std::path::Path::new(path), what));
    }
    #[cfg(debug_assertions)]
    if let Some(i) = flag("--gallery-capture") {
        let path = argv.get(i + 1).map(String::as_str).unwrap_or("gallery.png");
        let what = argv.get(i + 2).map(String::as_str).unwrap_or("");
        exit_app(devtest::gallery_capture(std::path::Path::new(path), what));
    }

    // `--dock-bench [frames]`: the dock's frame cost while a pointer sweeps its icons (offscreen).
    if let Some(i) = flag("--dock-bench") {
        let frames = argv.get(i + 1).and_then(|n| n.parse().ok()).unwrap_or(300);
        exit_app(bench::dock_bench(frames));
    }
    // `--frame-probe`: how frames are paced, in a small window for three seconds (no dock).
    if flag("--frame-probe").is_some() {
        exit_app(bench::frame_probe());
    }

    // Development: what the ported services read on this PC (`--probe`).
    if flag("--probe").is_some() {
        native::shell_events::start_shell_events(|_| {});
        services::taskbar_prefs::watch_taskbar_prefs();
        probe();
    }

    // One dock per user: a second launch is handed to the running one.
    let primary = runtime::instance::claim();
    // `--restore`: Windows' own taskbar back, a running dock closed first; works with no dock too.
    let restore = flag("--restore").is_some();
    if flag("--quit").is_some() || restore {
        if !primary {
            runtime::instance::forward(&["--quit".to_string()]);
            // The running dock closes and gives the taskbar back.
            for _ in 0..30 {
                if !native::win32::window_exists(dock::view::DOCK_TITLE) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        exit_app(if restore {
            native::dock_window::restore_main()
        } else {
            0
        });
    }
    if !primary {
        let code = if runtime::instance::forward(&argv) { 0 } else { 1 };
        exit_app(code);
    }
    let code = app::run(&argv);
    exit_app(code);
}

/// Prints what the ported modules read on this PC: a smoke test of the port so far.
fn probe() {
    use theme::ui;
    let prefs = services::taskbar_prefs::get();
    println!(
        "WindowsBar (Rust) {} — port in progress, see PORTING.md",
        env!("CARGO_PKG_VERSION")
    );
    println!("config dir      {}", config::config_dir().display());
    println!(
        "widgets         {:?}",
        config::get(|c| c.widgets.iter().map(|w| w.kind.clone()).collect::<Vec<_>>())
    );
    println!("system scale    {}", native::shell_icon::system_scale());
    println!("taskbar         {prefs:?}");
    println!("dock align      {:?}", services::taskbar_prefs::dock_align());
    println!(
        "bar {} · tile {} · icon {} · slot {} · plate {}",
        ui::dock::height(),
        ui::tile::height(),
        ui::app::icon(),
        ui::app::slot(),
        ui::app::plate()
    );
    // The runtime: a worker result and two timers, then the loop ends.
    let started = std::time::Instant::now();
    rt::spawn(services::autostart::read_autostart, move |on| {
        println!("autostart       {on} ({} ms)", started.elapsed().as_millis())
    });
    let ticks = std::rc::Rc::new(std::cell::Cell::new(0));
    let t = ticks.clone();
    let every = rt::set_interval(20, move || t.set(t.get() + 1));
    rt::set_timeout(300, move || {
        rt::clear(every);
        println!("timers          interval fired {} times in 300 ms", ticks.get());
        rt::set_timeout(1500, || rt::quit(0));
    });
    let code = rt::run();
    exit_app(code);
}
