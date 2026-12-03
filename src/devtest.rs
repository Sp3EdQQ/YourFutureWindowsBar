//! Development aids for the engine's input and the gallery (debug builds only), runnable while
//! another dock holds the single-instance lock: nothing here docks, hides the taskbar or saves.
//!
//! `--engine-test`: drives a real window with simulated pointer, keys and wheel (drag & drop,
//! clicks, Esc, the keyboard focus and a text field, a scroll box) and prints what happened.
//! `--gallery-capture out.png [settings|<widget id>]`: the gallery window, screenshot to a PNG.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use crate::ui::controls::{Modal, input, modal, select};
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{El, column, label, pressable, row, scroll, view};

type Log = Rc<RefCell<Vec<String>>>;

fn item(name: &'static str, log: &Log) -> El {
    let (l1, l2, l3, l4, l5, l6, l7) = (
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
    );
    pressable()
        .key(name)
        .id(name)
        .draggable()
        .drop_target()
        .on_click(move || l1.borrow_mut().push(format!("click {name}")))
        .on_drag_start(move |_| l2.borrow_mut().push(format!("start {name}")))
        .on_drag_move(move |e| {
            let mut l = l3.borrow_mut();
            let line = format!("move {name} over {}", e.over.unwrap_or_default());
            if l.last() != Some(&line) {
                l.push(line);
            }
        })
        .on_drag_end(move |cancelled| l4.borrow_mut().push(format!("end {name} cancelled={cancelled}")))
        .on_drag_enter(move |source| l5.borrow_mut().push(format!("enter {name} from {source}")))
        .on_drag_leave(move || l6.borrow_mut().push(format!("leave {name}")))
        .on_drop(move |e| l7.borrow_mut().push(format!("drop on {name} from {}", e.source)))
        .s(|s| s.w(80).h(60).bg("#333"))
}

/// The select's value and whether the dialog is open.
#[derive(Default)]
struct Extra {
    choice: String,
    dialog: bool,
}

fn test_view(log: &Log, text: &Rc<RefCell<String>>, extra: &Rc<RefCell<Extra>>) -> El {
    let t = text.clone();
    let value = text.borrow().clone();
    let (e1, e2, e3) = (extra.clone(), extra.clone(), extra.clone());
    let choice = extra.borrow().choice.clone();
    if extra.borrow().dialog {
        modal(
            Modal::new("Okno", move || e3.borrow_mut().dialog = false),
            label("Treść", 14, "#fff"),
        );
    }
    column()
        .s(|s| s.flex(1).padding(10).gap(10).bg("#111"))
        .child(
            row()
                .s(|s| s.gap(10))
                .child(item("A", log))
                .child(item("B", log))
                .child(item("C", log)),
        )
        .child(
            view()
                .s(|s| s.w(240))
                .child(input("field", &value, "Wpisz…", false, move |v| *t.borrow_mut() = v)),
        )
        .child(
            row()
                .s(|s| s.gap(10))
                .child(select(
                    "sel",
                    &choice,
                    &[("a".into(), "Alfa".into()), ("b".into(), "Beta".into())],
                    120.0,
                    move |v| e1.borrow_mut().choice = v,
                ))
                .child(
                    pressable()
                        .id("open")
                        .on_click(move || e2.borrow_mut().dialog = true)
                        .s(|s| s.w(60).h(30).bg("#333")),
                ),
        )
        .child(
            scroll()
                .key("list")
                .id("list")
                .s(|s| s.w(200).h(100))
                .children((0..12).map(|i| {
                    label(format!("Wiersz {i}"), 14, "#fff")
                        .key(format!("r{i}"))
                        .id(format!("r{i}"))
                        .s(|s| s.h(30))
                })),
        )
}

fn center(w: &Window, id: &str) -> (f32, f32) {
    w.rect_of(id).map(|r| r.center()).unwrap_or((0.0, 0.0))
}

fn check(ok: &mut bool, what: &str, got: &[String], want: &[&str]) {
    let pass = got.iter().map(String::as_str).eq(want.iter().copied());
    *ok &= pass;
    println!("{} {what}", if pass { "PASS" } else { "FAIL" });
    if !pass {
        println!("   got:  {got:?}\n   want: {want:?}");
    }
}

/// Runs the engine test; the exit code is 0 when everything passed.
pub fn engine_test() -> i32 {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let text = Rc::new(RefCell::new(String::new()));
    let extra = Rc::new(RefCell::new(Extra {
        choice: "a".into(),
        dialog: false,
    }));
    let (l, t, x) = (log.clone(), text.clone(), extra.clone());
    let window = match open(
        WindowOptions {
            title: "WindowsBar engine test".into(),
            x: 100,
            y: 100,
            width: 400,
            height: 380,
            tool: true,
            ..Default::default()
        },
        move || test_view(&l, &t, &x),
    ) {
        Ok(w) => w,
        Err(error) => {
            eprintln!("window: {error}");
            return 1;
        }
    };
    let w = &window;
    let mut ok = true;
    let take = || std::mem::take(&mut *log.borrow_mut());

    // A drag from A over B, dropped there.
    let (ax, ay) = center(w, "A");
    let (bx, by) = center(w, "B");
    w.simulate_pointer(ax, ay);
    w.simulate_button(true);
    w.simulate_pointer(ax + 2.0, ay);
    w.simulate_pointer(bx, by);
    w.simulate_button(false);
    check(
        &mut ok,
        "drag A onto B",
        &take(),
        &[
            "start A",
            "enter B from A",
            "move A over B",
            "drop on B from A",
            "end A cancelled=false",
        ],
    );

    // A press and release without moving is a click, not a drag.
    w.simulate_pointer(ax, ay);
    w.simulate_button(true);
    w.simulate_button(false);
    check(&mut ok, "click A", &take(), &["click A"]);

    // Esc cancels a drag: the target is left, the source told.
    let (cx, cy) = center(w, "C");
    w.simulate_pointer(ax, ay);
    w.simulate_button(true);
    w.simulate_pointer(cx, cy);
    w.simulate_key(0x1B);
    w.simulate_pointer(cx + 5.0, cy);
    w.simulate_button(false);
    check(
        &mut ok,
        "Esc cancels",
        &take(),
        &[
            "start A",
            "enter C from A",
            "move A over C",
            "leave C",
            "end A cancelled=true",
        ],
    );

    // The text field: a click focuses it, typing and the arrows edit it.
    let (fx, fy) = center(w, "field");
    w.simulate_pointer(fx, fy);
    w.simulate_button(true);
    w.simulate_button(false);
    w.simulate_char('a');
    w.simulate_char('b');
    w.simulate_key(0x25);
    w.simulate_char('X');
    let typed = text.borrow().clone();
    check(&mut ok, "typing in the field", &[typed], &["aXb"]);
    // A press elsewhere takes the focus away: typing goes nowhere.
    w.simulate_pointer(ax, ay);
    w.simulate_button(true);
    w.simulate_button(false);
    take();
    w.simulate_char('Q');
    let typed = text.borrow().clone();
    check(&mut ok, "focus leaves the field", &[typed], &["aXb"]);

    // The scroll box: the wheel moves its rows up, clamped to the content.
    w.render_now();
    let before = w.rect_of("r0").map(|r| r.y).unwrap_or(0.0);
    let list = w.rect_of("r3").map(|r| r.center()).unwrap_or((0.0, 0.0));
    w.simulate_pointer(list.0, list.1);
    w.simulate_wheel(-1.0);
    let after = w.rect_of("r0").map(|r| r.y).unwrap_or(0.0);
    check(&mut ok, "wheel scrolls", &[format!("{}", before - after)], &["48"]);
    w.simulate_wheel(-20.0);
    let end = w.rect_of("r11").map(|r| r.y + r.h).unwrap_or(0.0);
    let bottom = w.rect_of("list").map(|r| r.y + r.h);
    let at_end = bottom.is_some_and(|b| (b - end).abs() < 0.5);
    if !at_end {
        println!(
            "   list {:?} r0 {:?} r11 {:?}",
            w.rect_of("list"),
            w.rect_of("r0"),
            w.rect_of("r11")
        );
    }
    check(&mut ok, "scroll clamps at the end", &[at_end.to_string()], &["true"]);

    // The drop-down: a click opens its list over the window, a click on an option picks it.
    let click = |id: &str| {
        let (x, y) = center(w, id);
        w.simulate_pointer(x, y);
        w.simulate_button(true);
        w.simulate_button(false);
        w.render_now();
    };
    click("sel");
    let listed = w.rect_of("sel:b").is_some();
    check(&mut ok, "select opens its list", &[listed.to_string()], &["true"]);
    click("sel:b");
    let chosen = extra.borrow().choice.clone();
    let closed = w.rect_of("sel:b").is_none();
    check(
        &mut ok,
        "an option is picked and the list closes",
        &[chosen, closed.to_string()],
        &["b", "true"],
    );

    // The dialog: open, Esc closes it.
    click("open");
    let open = extra.borrow().dialog;
    w.simulate_key(0x1B);
    let after = extra.borrow().dialog;
    check(
        &mut ok,
        "Esc closes the dialog",
        &[open.to_string(), after.to_string()],
        &["true", "false"],
    );

    window.close();
    println!("{}", if ok { "ALL PASSED" } else { "SOME FAILED" });
    if ok { 0 } else { 1 }
}

/// Paints `view` offscreen at `w` × `h` (logical px, scale 1) to `path`.
fn paint_view(view: &dyn Fn() -> El, w: f32, h: f32, path: &Path) -> windows::core::Result<()> {
    use crate::ui::color::Color;
    use crate::ui::d2d::{offscreen, save_png};
    use crate::ui::layout::{apply_scroll, build};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let Some(root) = crate::ui::window::run_view(view) else {
        return Ok(());
    };
    let mut frame = build(root, w, h);
    apply_scroll(&mut frame, &std::collections::HashMap::new());
    let target = offscreen(w as u32, h as u32, 96.0)?;
    let mut bitmaps = BitmapCache::default();
    let fill = Color::parse("#3a6ea5").unwrap_or(Color::BLACK);
    unsafe {
        target.target.BeginDraw();
        target.target.Clear(Some(&fill.d2d()));
    }
    // `WINDOWSBAR_RS_CAPTURE_HOVER=x,y`: painted as with the pointer there (hover and group hover).
    let hovered: std::collections::HashSet<u64> = std::env::var("WINDOWSBAR_RS_CAPTURE_HOVER")
        .ok()
        .and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?))
        })
        .map(|(x, y)| {
            crate::ui::layout::hit(&frame, x, y)
                .into_iter()
                .map(|i| frame.nodes[i].ident)
                .collect()
        })
        .unwrap_or_default();
    let nodes = &frame.nodes;
    let hover_paint = |_: usize, n: &crate::ui::layout::FNode| {
        let mut state = crate::ui::StateStyle::default();
        if let Some(g) = &n.style.group_hover {
            let mut p = n.parent;
            while let Some(i) = p {
                if nodes[i].style.group == Some(true) && hovered.contains(&nodes[i].ident) {
                    state.merge(g);
                    break;
                }
                p = nodes[i].parent;
            }
        }
        if let Some(h) = &n.style.hover
            && hovered.contains(&n.ident)
        {
            state.merge(h);
        }
        n.style.paint_with(Some(&state))
    };
    if hovered.is_empty() {
        Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
    } else {
        Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &hover_paint)?;
    }
    unsafe { target.target.EndDraw(None, None)? };
    save_png(&target.bitmap, path)?;
    println!("{} ({} nodes)", path.display(), frame.nodes.len());
    Ok(())
}

/// The dock's view (`edit`: in edit mode, as while the gallery is open) painted offscreen.
pub fn dock_capture(path: &Path, edit: bool) -> i32 {
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    crate::dock::set_dock_ui(|u| {
        u.shown = true;
        u.editing = edit;
    });
    // `WINDOWSBAR_RS_CAPTURE_SIZE=WxH`: another size than the bottom bar's 1200 × 70 (a side column).
    let (w, h) = std::env::var("WINDOWSBAR_RS_CAPTURE_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        })
        .unwrap_or((1200.0, 70.0));
    // The room along the edge, as the dock's window reports it: the apps get their slots.
    crate::widgets::magnify::set_dock_room_screen(if w > h { w } else { h });
    // `WINDOWSBAR_RS_CAPTURE_DROP=<widget id>`: that folder stack's tile as while files are dragged over it.
    if let Ok(id) = std::env::var("WINDOWSBAR_RS_CAPTURE_DROP") {
        crate::widgets::builtin::stacks::show_dragged_over(&id);
    }
    // `WINDOWSBAR_RS_CAPTURE_SECONDARY=1`: the dock of another display instead, drawn for the
    // primary one (its windows stand in for the other display's).
    let secondary = std::env::var("WINDOWSBAR_RS_CAPTURE_SECONDARY").is_ok().then(|| {
        std::mem::forget(crate::services::windows::windows_poller());
        crate::native::monitors::monitors()
            .into_iter()
            .find(|m| m.primary)
            .map(|m| m.bounds)
            .unwrap_or_default()
    });
    let view = move || match secondary {
        Some(m) => crate::dock::secondary::capture_view(m),
        None => crate::dock::view::dock_view(
            // `WINDOWSBAR_RS_CAPTURE_BAR=second`: the second bar's view instead of the dock's.
            if std::env::var("WINDOWSBAR_RS_CAPTURE_BAR").is_ok_and(|b| b == "second") {
                crate::native::dock_window::Bar::Second
            } else {
                crate::native::dock_window::Bar::Main
            },
            std::rc::Rc::new(|_, _| {}),
            std::rc::Rc::new(|| {}),
        ),
    };
    let _ = crate::ui::window::run_view(&view);
    let path = path.to_path_buf();
    // Widgets whose first reading takes longer (USB receivers) can be given more time.
    let wait = std::env::var("WINDOWSBAR_RS_CAPTURE_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500);
    crate::rt::set_timeout(wait, move || {
        let code = match paint_view(&view, w, h, &path) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[dock-capture] {error}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// Paints the gallery's view offscreen at 980 × 660 to `path` (`WINDOWSBAR_RS_CAPTURE_HEIGHT`
/// paints it taller, so a long settings page shows whole), scrolled down `scroll` px.
fn paint_gallery(path: &Path, scroll: f32) -> windows::core::Result<()> {
    use crate::ui::color::Color;
    use crate::ui::d2d::{offscreen, save_png};
    use crate::ui::layout::{apply_scroll, build};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let Some(root) = crate::ui::window::run_view(&crate::gallery::gallery_view) else {
        return Ok(());
    };
    let height = std::env::var("WINDOWSBAR_RS_CAPTURE_HEIGHT")
        .ok()
        .and_then(|h| h.parse::<u32>().ok())
        .unwrap_or(660)
        .clamp(200, 6000);
    let mut frame = build(root, 980.0, height as f32);
    // Every scrolling box moved down by `scroll` (clamped to its end), to see a page's bottom.
    // The first pass moves nothing (no offsets) and lists the scrolling boxes.
    let offsets = apply_scroll(&mut frame, &std::collections::HashMap::new())
        .into_iter()
        .map(|(ident, _, _)| (ident, scroll))
        .collect();
    apply_scroll(&mut frame, &offsets);
    let target = offscreen(980, height, 96.0)?;
    let mut bitmaps = BitmapCache::default();
    let fill = Color::parse("#171719").unwrap_or(Color::BLACK);
    unsafe {
        target.target.BeginDraw();
        target.target.Clear(Some(&fill.d2d()));
    }
    Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
    unsafe { target.target.EndDraw(None, None)? };
    save_png(&target.bitmap, path)?;
    println!("{} ({} nodes)", path.display(), frame.nodes.len());
    Ok(())
}

/// The gallery (on `what`: "settings", or a widget id whose settings dialog opens) painted
/// offscreen to `path`: no window opens, nothing takes the screen.
/// The gallery window live on screen: opened, left to settle, captured from the screen, closed.
pub fn gallery_live(path: std::path::PathBuf, page: &str) -> i32 {
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    crate::gallery::open_gallery(match page {
        "settings" => crate::gallery::Page::Settings,
        "themes" => crate::gallery::Page::Themes,
        _ => crate::gallery::Page::Widgets,
    });
    crate::rt::set_timeout(2500, move || {
        let title = crate::native::wide::encode_wide(crate::gallery::GALLERY_TITLE);
        let hwnd = unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(
                windows::core::w!("WindowsBarRs.Window"),
                crate::native::wide::pcwstr(&title),
            )
        };
        let code = match hwnd {
            Ok(h) if !h.is_invalid() => match crate::snapshot::capture_window(h, &path) {
                Ok(()) => {
                    println!("{}", path.display());
                    0
                }
                Err(error) => {
                    elog!("[gallery-live] {error}");
                    1
                }
            },
            _ => {
                elog!("[gallery-live] no gallery window");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

pub fn gallery_capture(path: &Path, what: &str) -> i32 {
    // "settings@1500": the page scrolled down 1500 px.
    let (what, scroll) = match what.split_once('@') {
        Some((w, px)) => (w, px.parse().unwrap_or(0.0)),
        None => (what, 0.0),
    };
    // "settings?skr": the settings searched for "skr".
    let what = match what.split_once('?') {
        Some((w, query)) => {
            crate::gallery::settings::set_search(query);
            w
        }
        None => what,
    };
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    if what == "settings" {
        crate::gallery::set_gallery_page(crate::gallery::Page::Settings);
    } else if what == "themes" {
        crate::gallery::set_gallery_page(crate::gallery::Page::Themes);
    } else if let Some(colour) = what.strip_prefix("themes#") {
        // "themes#accent": the themes page with the custom accent's sliders open.
        crate::gallery::set_gallery_page(crate::gallery::Page::Themes);
        crate::gallery::themes::open_picker(colour);
    } else {
        crate::gallery::set_gallery_page(crate::gallery::Page::Widgets);
        if !what.is_empty() {
            crate::widgets::edit_widget_settings(Some(what));
        }
    }
    // The first paint mounts the previews; their data arrives on the loop before the second.
    let _ = crate::ui::window::run_view(&crate::gallery::gallery_view);
    let path = path.to_path_buf();
    crate::rt::set_timeout(1500, move || {
        let code = match paint_gallery(&path, scroll) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[gallery-capture] {error}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// Exports a backup into `dir`, changes the configuration (a new profile, a switch, another
/// corner radius), imports the backup and prints what the configuration holds at each step.
pub fn backup_check(dir: &Path) -> i32 {
    let show = |step: &str| {
        let (radius, theme, active, names) = crate::config::get(|c| {
            (
                c.corner_radius,
                c.theme.clone(),
                c.active_profile.clone(),
                c.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
            )
        });
        println!("{step}: radius {radius}, theme {theme}, active {active:?}, profiles {names:?}");
    };
    crate::theme::follow_look();
    show("start");
    let file = dir.join(crate::backup::default_name());
    if let Err(e) = crate::backup::export_to(&file) {
        println!("export failed: {e}");
        return 1;
    }
    println!(
        "exported {} ({} bytes)",
        file.display(),
        std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0)
    );
    // Profil 1 keeps the start; Profil 2 (a copy, then in use) gets radius 30; switching back
    // and forth swaps them.
    crate::profiles::create();
    crate::profiles::create();
    crate::config::update(|c| c.corner_radius = 30.0);
    show("two profiles");
    let ids = crate::config::get(|c| c.profiles.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    crate::profiles::switch_to(&ids[0]);
    show("switched to Profil 1");
    crate::profiles::switch_to(&ids[1]);
    show("switched to Profil 2");
    // Without the theme's folder, the import has to bring it back.
    if let Some(folder) = crate::config::get(|c| c.theme.strip_prefix("user:").map(str::to_string)) {
        let _ = std::fs::remove_dir_all(crate::theme_packs::user_dir().join(&folder));
        println!("removed theme folder {folder}");
    }
    match crate::backup::import_from(&file) {
        Ok(done) => println!("imported: {} profiles, theme {:?}", done.profiles, done.theme),
        Err(e) => {
            println!("import failed: {e}");
            return 1;
        }
    }
    show("after import");
    let theme_dir = crate::config::get(|c| c.theme.strip_prefix("user:").map(str::to_string))
        .map(|f| crate::theme_packs::user_dir().join(f));
    if let Some(dir) = theme_dir {
        let count = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
        println!("theme folder {} has {count} entries", dir.display());
    }
    crate::config::flush();
    0
}

/// Registers Ctrl+Alt+Shift+F12, presses it with synthetic keys and waits for WM_HOTKEY.
pub fn hotkey_check() -> i32 {
    use crate::native::hotkeys::{Combo, set_hotkeys};
    let combo = Combo::parse("Ctrl+Alt+Shift+F12").expect("combo");
    let refused = set_hotkeys(vec![(
        combo,
        std::rc::Rc::new(|| {
            println!("hotkey arrived");
            crate::rt::quit(0);
        }),
    )]);
    if !refused.is_empty() {
        println!("refused: taken by another program");
        return 2;
    }
    crate::rt::set_timeout(100, || crate::native::win32::tap_keys(&[0x11, 0x12, 0x10, 0x7B]));
    crate::rt::set_timeout(2000, || {
        println!("no hotkey within 2 s");
        crate::rt::quit(1);
    });
    let code = crate::rt::run();
    set_hotkeys(Vec::new());
    code
}

/// The dock's flyouts painted offscreen to `path` with live data, after they have read what they
/// show: `what` is "sound" (or "sound:out" / "sound:in" with that device list folded open),
/// "quick" or "wifi" (quick settings and the Wi-Fi list; "quick:demo" / "wifi:demo" with a
/// laptop's data), or "media" (the media flyout, with the player's own volume; "media:next" on
/// its next player). No window opens.
pub fn flyout_capture(path: &Path, what: &str) -> i32 {
    use crate::menu::system_flyout::{Page, hold_page, panel_view};
    crate::theme::follow_look();
    // "media:next": the next player's page, as the flyout's arrow shows it.
    if what == "media:next" {
        crate::rt::set_timeout(1000, || crate::services::media::cycle_source(1));
    }
    // "todo", "todo:routines", "todo:menu", "todo:empty": the to-do panel over sample tasks and
    // routines (a gallery-style instance, so nothing is saved).
    if let Some(page) = what.strip_prefix("todo") {
        return todo_capture(path, page.trim_start_matches(':'));
    }
    // "grid", "grid:small": the dock menu's icon grid over sample icons, at the apps' size or as
    // compact as the tray's hidden icons.
    if let Some(variant) = what.strip_prefix("grid") {
        return grid_capture(path, variant == ":small");
    }
    // "stack" (24 sample files: the grid full, "Pokaż wszystkie"), "stack:few" (7),
    // "stack:empty", "stack:menu" (a file's right-click menu open), "stack:live" and
    // "stack:live-reduced" (on screen, frames mid-animation; the second as with Windows'
    // Animation effects off): the folder stack's grid over a sample folder in %TEMP%.
    if let Some(page) = what.strip_prefix("stack") {
        return stack_capture(path, page.trim_start_matches(':'));
    }
    // "start", "start:all", "start:power", "start:search:<text>": the dock's Start menu.
    if let Some(page) = what.strip_prefix("start") {
        let page = page.trim_start_matches(':').to_string();
        let path = path.to_path_buf();
        let shown = page.clone();
        let view = move || crate::menu::start_menu::capture_view(&shown);
        let _ = crate::ui::window::run_view(&view);
        // Every app's icon takes a while (a few each tick): "all" waits longer.
        let wait = if page == "all" { 15_000 } else { 5000 };
        crate::rt::set_timeout(wait, move || {
            let _ = crate::ui::window::run_view(&view);
            crate::rt::set_timeout(1500, move || {
                let code = match paint_view(&view, 660.0, 700.0, &path) {
                    Ok(()) => 0,
                    Err(error) => {
                        elog!("[flyout-capture] {error}");
                        1
                    }
                };
                crate::rt::quit(code);
            });
        });
        return crate::rt::run();
    }
    let (view, holds): (Box<dyn Fn() -> El>, Vec<crate::util::Unsub>) = if what.starts_with("media") {
        let holds = vec![
            crate::services::media::use_media(),
            crate::services::audio_mixer::watch_player(),
        ];
        (Box::new(crate::menu::media_flyout::capture_view), holds)
    } else if let Some(page) = what.strip_suffix(":demo") {
        // The quick settings pages as a laptop shows them (this PC may have no Wi-Fi).
        quick_demo();
        let page = if page == "wifi" { Page::Wifi } else { Page::Quick };
        (Box::new(move || panel_view(page)), Vec::new())
    } else {
        crate::menu::system_flyout::fold_devices(match what {
            "sound:out" => Some(crate::native::status::AudioFlow::Render),
            "sound:in" => Some(crate::native::status::AudioFlow::Capture),
            _ => None,
        });
        let page = match what {
            "quick" => Page::Quick,
            "wifi" => Page::Wifi,
            _ => Page::Sound,
        };
        (Box::new(move || panel_view(page)), hold_page(page))
    };
    let _ = crate::ui::window::run_view(&*view);
    let path = path.to_path_buf();
    crate::rt::set_timeout(3000, move || {
        let code = match paint_view(&*view, 380.0, 720.0, &path) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[flyout-capture] {error}");
                1
            }
        };
        for release in holds {
            release();
        }
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// The dock menu's grid panel over 13 sample icons: apps' 16 px shell icons (a tray icon arrives
/// at that size at 100%) and glyphs. Its size is printed as "panel WxH".
fn grid_capture(path: &Path, small_icons: bool) -> i32 {
    use crate::menu::{Menu, MenuItem};
    use crate::native::shell_icon::shell_icon_pixels;
    crate::theme::follow_look();
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let apps = [
        "explorer.exe",
        "System32\\notepad.exe",
        "System32\\SndVol.exe",
        "System32\\Taskmgr.exe",
        "System32\\cmd.exe",
        "System32\\control.exe",
        "System32\\mmc.exe",
    ];
    let mut items: Vec<MenuItem> = apps
        .iter()
        .map(|exe| {
            let px = shell_icon_pixels(&format!("{root}\\{exe}"), 16)
                .map(|p| std::rc::Rc::new(crate::ui::image::Pixels::new(p.width, p.height, p.rgba)));
            MenuItem::new(exe, || {}).image(px)
        })
        .collect();
    for icon in ["settings", "bell", "folder", "search", "star", "download"] {
        items.push(MenuItem::new(icon, || {}).icon(icon));
    }
    let menu = Menu {
        title: "Ukryte ikony".into(),
        grid: true,
        small_icons,
        sections: vec![items],
        ..Default::default()
    };
    let view = move || crate::menu::dock_menu::capture_grid(&menu);
    let _ = crate::ui::window::run_view(&view);
    let path = path.to_path_buf();
    crate::rt::set_timeout(1000, move || {
        if let Some(root) = crate::ui::window::run_view(&view) {
            let frame = crate::ui::layout::build(root, 320.0, 240.0);
            if let Some(panel) = frame.find_id(crate::menu::dock_menu::capture_panel_id()) {
                println!("panel {}x{}", panel.rect.w, panel.rect.h);
            }
        }
        let code = match paint_view(&view, 320.0, 240.0, &path) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[flyout-capture] {error}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// The to-do panel driven on screen (`--todo-test`) over a sample widget that saves nothing.
pub fn todo_live_test() -> i32 {
    crate::widgets::builtin::register_all();
    let mut instance = crate::config::WidgetInstance::new("preview:todo-test", "productivity-todos");
    instance.config.insert(
        "tasks".into(),
        serde_json::Value::String("Zaplanować sprint; x Raport".into()),
    );
    match crate::widgets::host::mount_widget(&instance) {
        Some(m) => crate::menu::todo_flyout::live_test(&m.instance_id),
        None => 1,
    }
}

/// The to-do panel over a mounted sample widget: tasks, and routines with streaks around today.
fn todo_capture(path: &Path, page: &str) -> i32 {
    use crate::services::todos::{self as todo, Routine};
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    let today = todo::today();
    let routine = |text: &str, days: u8, done: &[i64]| {
        let mut r = Routine::new(text, days);
        for d in done {
            r.set_done(today + d, true);
        }
        r
    };
    let every_day: Vec<i64> = (-11..=0).collect();
    let routines = vec![
        routine("Wypić 2 l wody", todo::DAILY, &every_day),
        routine("Czytać 20 min", todo::DAILY, &[-6, -5, -4, -3, -2, -1]),
        routine("Trening", 0b0100101, &[-12, -10, -7, -5, -3]),
        routine("Medytacja", todo::WORKDAYS, &[-3, -2, -1]),
        routine("Przegląd tygodnia", 0b1000000, &[-6]),
    ];
    let mut instance = crate::config::WidgetInstance::new("preview:todo-capture", "productivity-todos");
    if page != "empty" {
        instance.config.insert(
            "tasks".into(),
            serde_json::Value::String(
                "x Przejrzeć pull request; Zaplanować sprint; Zadzwonić do klienta; x Odpowiedzieć na e-maile; Kupić prezent dla Ani"
                    .into(),
            ),
        );
        instance.config.insert("routines".into(), todo::routines_value(&routines));
    }
    let Some(mounted) = crate::widgets::host::mount_widget(&instance) else {
        return 1;
    };
    let (id, page) = (mounted.instance_id.clone(), page.to_string());
    let view = move || crate::menu::todo_flyout::capture_view(&id, &page);
    let _ = crate::ui::window::run_view(&view);
    let path = path.to_path_buf();
    crate::rt::set_timeout(1200, move || {
        let code = match paint_view(&view, 400.0, 780.0, &path) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[flyout-capture] {error}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// Sample items of a folder stack, newest first ("/" ends a folder).
const STACK_SAMPLES: [&str; 24] = [
    "Faktura 2026-11.pdf",
    "Raport kwartalny Q3 2026 — wersja ostateczna.docx",
    "IMG_20261128_154233.jpg",
    "Nowy folder/",
    "zdjęcia_z_wakacji_w_górach.zip",
    "notatki.txt",
    "Prezentacja.pptx",
    "dane.xlsx",
    "film.mp4",
    "README.md",
    "plan-podróży-do-Krakowa-listopad.pdf",
    "muzyka.mp3",
    "kopia zapasowa.7z",
    "obraz.png",
    "skan dokumentu 001.pdf",
    "lista zakupów.txt",
    "wykres.svg",
    "instrukcja obsługi pralki.pdf",
    "Projekty/",
    "certyfikat.cer",
    "archiwum.tar.gz",
    "mapa.kml",
    "styl.css",
    "skrypt.ps1",
];

/// The folder stack's grid over a sample folder (see `flyout_capture`).
fn stack_capture(path: &Path, page: &str) -> i32 {
    use crate::widgets::builtin::stacks::{Entry, set_listing};
    crate::theme::follow_look();
    let count = match page {
        "empty" => 0,
        "few" => 7,
        _ => STACK_SAMPLES.len(),
    };
    let folder = std::env::temp_dir().join(format!("wb-stack-capture-{count}"));
    let _ = std::fs::remove_dir_all(&folder);
    if let Err(error) = std::fs::create_dir_all(&folder) {
        elog!("[flyout-capture] {error}");
        return 1;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut entries = Vec::new();
    for (i, sample) in STACK_SAMPLES.iter().take(count).enumerate() {
        let (name, dir) = match sample.strip_suffix('/') {
            Some(n) => (n, true),
            None => (*sample, false),
        };
        let p = folder.join(name);
        let made = if dir {
            std::fs::create_dir_all(&p)
        } else {
            std::fs::write(&p, b"WindowsBar")
        };
        if let Err(error) = made {
            elog!("[flyout-capture] {name}: {error}");
        }
        // One every 37 minutes, back from now: the first two arrived since the last look.
        entries.push(Entry {
            path: p.to_string_lossy().into_owned(),
            name: name.to_string(),
            dir,
            time: now - i as u64 * 37 * 60_000,
        });
    }
    let folder = folder.to_string_lossy().into_owned();
    set_listing(&folder, entries.clone());
    let new_since = now - 50 * 60_000;
    if let Some(mode) = page.strip_prefix("live") {
        crate::ui::anim::set_reduced_motion(mode == "-reduced");
        return stack_live(path, &folder, new_since);
    }
    let menu = (page == "menu").then(|| entries[1].path.clone());
    let view = move || crate::menu::stack_flyout::capture_view("stack-capture", &folder, new_since, menu.as_deref());
    let _ = crate::ui::window::run_view(&view);
    let path = path.to_path_buf();
    crate::rt::set_timeout(1200, move || {
        let code = match paint_view(&view, 500.0, 640.0, &path) {
            Ok(()) => 0,
            Err(error) => {
                elog!("[flyout-capture] {error}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// The grid in a real window on screen (it takes no focus), screenshot as it opens: from 0 to
/// 600 ms, to `path` with "-30ms" and so on before its extension.
fn stack_live(path: &Path, folder: &str, new_since: u64) -> i32 {
    let (w, h) = crate::menu::stack_flyout::capture_size(folder);
    let folder = folder.to_string();
    // Empty until the window has made its graphics (its first frame), as the flyout's window has
    // by the time it opens: the frames are then timed from the panel's first one.
    let shown = Rc::new(std::cell::Cell::new(false));
    let on = shown.clone();
    let panel = move || {
        if on.get() {
            crate::menu::stack_flyout::capture_view("stack-capture", &folder, new_since, None)
        } else {
            view().s(move |s| s.w(w).h(h))
        }
    };
    let (screen, _, scale) = crate::native::win32::monitor_at(0, 0);
    let (pw, ph) = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
    let window = match open(
        WindowOptions {
            title: "WindowsBar stack capture".into(),
            x: screen.left + (screen.right - screen.left - pw) / 2,
            y: screen.bottom - ph - (120.0 * scale) as i32,
            width: pw,
            height: ph,
            topmost: true,
            tool: true,
            no_activate: true,
            // An even backdrop, so the panel's edges show as it grows.
            clear: crate::ui::color::Color::parse("#3a6ea5").unwrap_or(crate::ui::color::Color::BLACK),
            ..Default::default()
        },
        panel,
    ) {
        Ok(w) => w,
        Err(error) => {
            elog!("[flyout-capture] {error}");
            return 1;
        }
    };
    let stem = path.with_extension("");
    let named = move |ms: u64| std::path::PathBuf::from(format!("{}-{ms}ms.png", stem.display()));
    let w = window.clone();
    crate::rt::set_timeout(700, move || {
        shown.set(true);
        w.render_now();
        for ms in [0u64, 30, 60, 90, 120, 160, 200, 260, 600] {
            let (hwnd, file) = (w.hwnd(), named(ms));
            crate::rt::set_timeout(ms, move || {
                if let Err(error) = crate::snapshot::capture_window(hwnd, &file) {
                    elog!("[flyout-capture] {error}");
                }
            });
        }
        crate::rt::set_timeout(800, move || {
            w.close();
            crate::rt::quit(0);
        });
    });
    crate::rt::run()
}

/// A laptop's quick settings: Wi-Fi on with networks around, Bluetooth switching on, Night Light
/// refused, the second network open for its key.
fn quick_demo() {
    use crate::native::wifi::Network;
    use crate::services::quick_settings::{Quick, WifiBusy, WifiList, set_demo};
    let net = |name: &str, signal: u32, auth: i32, secured: bool, connected: bool, profile: bool| Network {
        adapter: windows::core::GUID::zeroed(),
        name: name.into(),
        ssid: name.bytes().map(|b| format!("{b:02X}")).collect(),
        profile: if profile { name.into() } else { String::new() },
        signal,
        secured,
        connected,
        connectable: true,
        auth,
        cipher: if secured { 4 } else { 0 },
    };
    let networks = vec![
        net("Dom_5G", 92, 7, true, true, true),
        net("Sąsiad-2.4", 64, 7, true, false, false),
        net("Kawiarnia Pod Lipą", 48, 1, false, false, false),
        net("Biuro", 33, 9, true, false, false),
        net("Firma-Enterprise", 21, 6, true, false, false),
    ];
    set_demo(
        Quick {
            loading: false,
            state: [Some(true), Some(false), Some(false)],
            pending: [None, Some(true), None],
            error: [None, None, Some("Brak uprawnień".into())],
        },
        WifiList {
            loaded: true,
            busy: None::<WifiBusy>,
            has_adapter: true,
            selected: Some(networks[1].ssid.clone()),
            networks,
            message: None,
            remember: true,
        },
    );
}
