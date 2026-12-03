//! Folder stacks, after opentaskbar's DockStack and the macOS Dock's stacks: a folder on the dock
//! (Pobrane by default) whose icon previews its four newest items, 2×2, and whose flyout shows
//! the newest ones in a grid (menu::stack_flyout); a dot marks items that arrived since the flyout
//! was last opened. Files dragged onto the icon go into the folder through the folder's own shell
//! drop target, so Explorer's rules decide between a move and a copy. Browsers' partial downloads
//! stay out until they are renamed to their real names. The folder is watched with
//! FindFirstChangeNotification on a thread of its own, and read again off the UI thread when it
//! changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use serde_json::{Map, Value, json};

use crate::menu::MenuItem;
use crate::menu::stack_flyout;
use crate::native::dock_window::DockWindow;
use crate::native::drop_target::{HeldDrop, drop_files_on};
use crate::native::win32::cursor_pos;
use crate::rt;
use crate::services::icons::icon_for;
use crate::services::windows::launch;
use crate::theme::{device_px, ui};
use crate::ui::color::Color;
use crate::ui::file_drop::set_effect_hint;
use crate::ui::store::Store;
use crate::ui::{
    Animation, Easing, El, Fit, Justify, Prop, Sides, StateStyle, Style, Transform, column, image, row, view,
};
use crate::util::{Unsub, plural_pl};
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// One item of the folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub dir: bool,
    /// Its last change or its creation, the later, in ms since 1970.
    pub time: u64,
}

/// Partial downloads and Office's lock files: they come and go while a file is being written.
pub fn is_temporary(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".crdownload", ".part", ".partial", ".tmp", ".download"]
        .iter()
        .any(|ext| lower.ends_with(ext))
        || name.starts_with("~$")
}

/// The `n` newest entries, newest first (names break ties, so the order is stable).
pub fn newest(mut entries: Vec<Entry>, n: usize) -> Vec<Entry> {
    entries.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.name.cmp(&b.name)));
    entries.truncate(n);
    entries
}

/// The folder's items, hidden and system ones and temporary files left out.
fn read_folder(path: &str) -> Vec<Entry> {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let Ok(dir) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let ms = |t: std::io::Result<std::time::SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64)
    };
    dir.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().ok()?;
            if meta.file_attributes() & HIDDEN_OR_SYSTEM != 0 || is_temporary(&name) {
                return None;
            }
            Some(Entry {
                path: e.path().to_string_lossy().into_owned(),
                time: ms(meta.modified()).max(ms(meta.created())),
                dir: meta.is_dir(),
                name,
            })
        })
        .collect()
}

/// The user's Downloads folder (FOLDERID_Downloads), wherever it is redirected.
pub fn downloads_folder() -> String {
    crate::native::shell_item::known_folder_path("{374DE290-123F-4565-9164-39C4925E467B}")
}

/// The folder a stack shows: its own setting, else Downloads.
fn folder_of(ctx: &Ctx) -> String {
    let own = ctx.get_str("path");
    let own = own.trim().trim_matches('"');
    if own.is_empty() {
        downloads_folder()
    } else {
        // The shell parses only backslashes.
        own.replace('/', "\\")
    }
}

/// The last part of a path: the folder's name.
pub fn folder_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => path.to_string(),
    }
}

thread_local! {
    /// Each folder's items, newest first, as last read.
    static LISTINGS: Store<HashMap<String, Vec<Entry>>> = Store::default();
    /// The folder each stack watches, and how to stop watching it.
    static WATCHES: RefCell<HashMap<String, (String, Unsub)>> = RefCell::new(HashMap::new());
    static PENDING: RefCell<HashMap<String, rt::TimerId>> = RefCell::new(HashMap::new());
}

/// The folder's items, newest first, as last read (read again when the folder changes; the
/// windows that show them render again then).
pub fn listing(path: &str) -> Vec<Entry> {
    LISTINGS.with(|l| l.get().get(path).cloned().unwrap_or_default())
}

/// Development captures: the listing of `path` as given, not read.
#[cfg(debug_assertions)]
pub fn set_listing(path: &str, entries: Vec<Entry>) {
    LISTINGS.with(|l| l.update(|m| m.insert(path.to_string(), entries)));
}

/// Reads the folder off the UI thread; a burst of changes (a copy of many files) reads it once.
fn refresh(path: &str) {
    PENDING.with(|p| {
        if let Some(t) = p.borrow_mut().remove(path) {
            rt::clear(t);
        }
    });
    let key = path.to_string();
    let t = rt::set_timeout(250, move || {
        PENDING.with(|p| p.borrow_mut().remove(&key));
        let read = key.clone();
        rt::spawn(
            move || newest(read_folder(&read), usize::MAX),
            move |entries| {
                LISTINGS.with(|l| {
                    if l.get().get(&key) != Some(&entries) {
                        l.update(|m| m.insert(key, entries));
                    }
                })
            },
        );
    });
    PENDING.with(|p| p.borrow_mut().insert(path.to_string(), t));
}

/// Waits on the folder's change notification on a thread of its own until the returned function
/// stops it; each change reads the folder again.
fn watch(path: &str) -> Unsub {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
    let Ok(stop) = (unsafe { CreateEventW(None, true, false, None) }) else {
        return Box::new(|| {});
    };
    let stop_key = stop.0 as isize;
    let folder = path.to_string();
    std::thread::spawn(move || {
        let stop = HANDLE(stop_key as *mut _);
        let wide = windows::core::HSTRING::from(folder.as_str());
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let Ok(change) = (unsafe { FindFirstChangeNotificationW(&wide, false, filter) }) else {
            unsafe {
                let _ = CloseHandle(stop);
            }
            return;
        };
        loop {
            let woke = unsafe { WaitForMultipleObjects(&[change, stop], false, INFINITE) };
            if woke != WAIT_OBJECT_0 {
                break;
            }
            let f = folder.clone();
            rt::post(move || refresh(&f));
            if unsafe { FindNextChangeNotification(change) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = FindCloseChangeNotification(change);
            let _ = CloseHandle(stop);
        }
    });
    Box::new(move || unsafe {
        let _ = SetEvent(HANDLE(stop_key as *mut _));
    })
}

/// The stack `id` shows `path`: watched from now on (the old folder no longer), read now.
fn follow(id: &str, path: &str) {
    let same = WATCHES.with(|w| w.borrow().get(id).is_some_and(|(p, _)| p == path));
    if same {
        return;
    }
    let off = watch(path);
    if let Some((_, old)) = WATCHES.with(|w| w.borrow_mut().insert(id.to_string(), (path.to_string(), off))) {
        old();
    }
    refresh(path);
}

fn unfollow(id: &str) {
    if let Some((_, off)) = WATCHES.with(|w| w.borrow_mut().remove(id)) {
        off();
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// "1 element", "3 elementy", "12 elementów".
pub fn count_pl(n: usize) -> String {
    format!("{n} {}", plural_pl(n, "element", "elementy", "elementów"))
}

/// The tile's node: the flyout opens above it and a click on it closes the flyout again.
fn anchor_of(ctx: &Ctx) -> String {
    format!("tip:{}:stack", ctx.instance_id())
}

/// Opens the grid of the folder's newest items above the tile (or closes it, from the tile);
/// what arrived is no longer new, though the grid still marks it this once.
fn show_stack(ctx: &Ctx, path: &str, toggle: bool) {
    if toggle && stack_flyout::open_for(ctx.instance_id()) {
        stack_flyout::close_stack_flyout();
        return;
    }
    let seen = ctx.get("seen").as_u64().unwrap_or(0);
    ctx.set("seen", json!(now_ms()));
    stack_flyout::open_stack_flyout(ctx.instance_id(), path, &anchor_of(ctx), seen);
}

/// Picks another folder for the stack with the system folder dialog, opening where it is now.
/// Downloads picked is the default again (an empty setting).
fn change_folder(ctx: &Ctx, current: &str) {
    let owner = DockWindow::handle();
    let Some(path) = crate::native::file_dialog::pick_folder_dialog(owner, "Folder stosu", current) else {
        return;
    };
    let value = if path.eq_ignore_ascii_case(&downloads_folder()) {
        String::new()
    } else {
        path
    };
    if value != ctx.get_str("path") {
        // The new folder's items are not "new" all at once.
        ctx.set_quiet("seen", json!(now_ms()));
        ctx.set("path", json!(value));
    }
}

// ---------------------------------------------------------------- files dropped on the stack

/// A drag of files over a stack's tile.
struct Drag {
    /// The stack.
    id: String,
    folder: String,
    paths: Vec<String>,
    /// The folder's own drop target, held from the first move on (which gives the keys).
    held: Option<HeldDrop>,
    /// The keys (MK_*) and the effect (DROPEFFECT_*) of the last move.
    keys: u32,
    effect: u32,
}

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
    /// The stack whose tile files are dragged over ("" when none), for its highlight.
    static DRAG_OVER: Store<String> = Store::default();
    /// Each stack's last drop (how many so far, when in ms): its tile pulses for a moment.
    static PULSES: Store<HashMap<String, (u32, u64)>> = Store::default();
}

/// How long after a drop the tile's pulse may still be running (it ends sooner).
const PULSE_MS: u64 = 900;

/// Files are dragged over stack `id`'s tile now (its highlight).
fn dragged_over(id: &str) -> bool {
    DRAG_OVER.with(|o| *o.get() == id)
}

/// Development captures: stack `id`'s tile as while files are dragged over it.
#[cfg(debug_assertions)]
pub fn show_dragged_over(id: &str) {
    set_dragged_over(Some(id));
}

fn set_dragged_over(id: Option<&str>) {
    DRAG_OVER.with(|o| {
        o.update_if_changed(|o| match id {
            Some(z) => *o = z.to_string(),
            None => o.clear(),
        })
    });
}

/// DROPEFFECT_MOVE.
const MOVE: u32 = 2;

/// Every one of `paths` is in `folder` already.
fn all_inside(paths: &[String], folder: &str) -> bool {
    let folder = folder.trim_end_matches(['\\', '/']).to_lowercase();
    !paths.is_empty()
        && paths.iter().all(|p| {
            std::path::Path::new(p)
                .parent()
                .is_some_and(|d| d.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase() == folder)
        })
}

/// The effect a drop would have now, from the folder's own drop target, for the pointer. Files
/// already in the folder do not move into it, as in Explorer (its window refuses them; the
/// folder's drop target would not); Ctrl still copies them there.
fn drag_effect(keys: u32, point: (i32, i32)) -> u32 {
    // The shell is called with nothing borrowed: it may call back into the loop.
    let Some((held, folder, paths)) = DRAG.with(|d| {
        let mut d = d.borrow_mut();
        let drag = d.as_mut()?;
        drag.keys = keys;
        Some((drag.held.take(), drag.folder.clone(), drag.paths.clone()))
    }) else {
        return 0;
    };
    let (held, effect) = match held {
        Some(held) => {
            let effect = held.over(keys, point);
            (Some(held), effect)
        }
        None => match HeldDrop::enter(&folder, &paths, keys, point) {
            Some((held, effect)) => (Some(held), effect),
            None => (None, 0),
        },
    };
    let effect = if effect == MOVE && all_inside(&paths, &folder) {
        0
    } else {
        effect
    };
    DRAG.with(|d| {
        if let Some(drag) = d.borrow_mut().as_mut() {
            drag.held = held;
            drag.effect = effect;
        }
    });
    effect
}

fn drag_enter(id: &str, folder: &str, paths: &[String]) {
    let old = DRAG.with(|d| {
        d.borrow_mut().replace(Drag {
            id: id.to_string(),
            folder: folder.to_string(),
            paths: paths.to_vec(),
            held: None,
            keys: 0,
            effect: 0,
        })
    });
    drop(old);
    set_effect_hint(Some(Rc::new(drag_effect)));
    set_dragged_over(Some(id));
}

fn drag_leave(id: &str) {
    let gone = DRAG.with(|d| {
        let mut d = d.borrow_mut();
        if d.as_ref().is_some_and(|g| g.id == id) {
            d.take()
        } else {
            None
        }
    });
    if gone.is_some() {
        set_effect_hint(None);
    }
    // The folder's drop target is left as the drag goes.
    drop(gone);
    if dragged_over(id) {
        set_dragged_over(None);
    }
}

/// The files dropped on stack `id`: given to the folder's drop target once the engine's own Drop
/// has returned to the drag source (Explorer), with the keys of the last move; the tile pulses
/// when the folder took them. The folder watcher shows them.
fn drop_files(id: &str, folder: &str, paths: Vec<String>) {
    set_effect_hint(None);
    set_dragged_over(None);
    let drag = DRAG.with(|d| d.borrow_mut().take()).filter(|g| g.id == id);
    let point = cursor_pos();
    let id = id.to_string();
    match drag {
        Some(Drag {
            held: Some(held),
            keys,
            effect,
            ..
        }) => {
            if effect == 0 {
                // The folder takes none of these (they are in it already): left as dropped.
                return;
            }
            rt::set_timeout(0, move || {
                if held.finish(keys, point) {
                    pulse(&id);
                }
            });
        }
        _ => {
            if all_inside(&paths, folder) {
                return;
            }
            let folder = folder.to_string();
            rt::set_timeout(0, move || {
                if drop_files_on(&folder, &paths, point) {
                    pulse(&id);
                } else {
                    elog!("[stacks] the folder did not take the files: {folder}");
                }
            });
        }
    }
}

fn pulse(id: &str) {
    PULSES.with(|p| {
        p.update(|m| {
            let e = m.entry(id.to_string()).or_insert((0, 0));
            e.0 += 1;
            e.1 = now_ms();
        })
    });
}

/// `el` (the tile) takes files dragged in from Explorer into stack `id`'s folder.
fn file_drop_zone(el: El, id: &str, folder: &str) -> El {
    let (i1, i2, i3) = (id.to_string(), id.to_string(), id.to_string());
    let (f1, f2) = (folder.to_string(), folder.to_string());
    el.on_file_drag_enter(move |paths| drag_enter(&i1, &f1, paths))
        .on_file_drag_leave(move || drag_leave(&i2))
        .on_file_drop(move |e| drop_files(&i3, &f2, e.paths))
}

/// The accent, at `alpha`.
fn accent(alpha: f32) -> Color {
    Color::parse(ui::BLUE)
        .unwrap_or(Color::rgba8(10, 132, 255, 1.0))
        .with_alpha(alpha)
}

/// The tile's icon: larger while files hover over it, and popping (with a glow behind it) for a
/// moment after a drop. Under reduced motion only the glow shows.
fn drop_feedback(id: &str, icon: El, over: bool) -> El {
    let (count, at) = PULSES.with(|p| p.get().get(id).copied().unwrap_or((0, 0)));
    let recent = count > 0 && now_ms().saturating_sub(at) < PULSE_MS;
    let mut glow = view().s(|s| s.absolute().inset(-3).radius(8).bg(accent(0.45)).opacity(0));
    let mut pop = view()
        .key(format!("pulse-{count}"))
        .s(|s| s.relative().align(crate::ui::Align::Center).justify(Justify::Center));
    if recent {
        glow = glow.s(|s| {
            s.animation(Some(
                Animation::new(StateStyle::new().opacity(1), 700.0).easing(Easing::EaseOut),
            ))
        });
        pop = pop.s(|s| {
            s.animation(Some(
                Animation::new(StateStyle::new().transform(Transform::scale(1.24)), 480.0).easing(Easing::Spring),
            ))
        });
    }
    let grow = view()
        .s(move |s| {
            s.transform(Transform::scale(if over { 1.1 } else { 1.0 })).transition(
                Prop::Transform,
                160.0,
                Easing::EaseOut,
            )
        })
        .child(icon);
    pop.child(glow).child(grow)
}

/// The four newest items' icons, 2×2, or the folder's own icon while it is empty.
fn preview_icon(path: &str, entries: &[Entry], size: f32) -> crate::ui::El {
    if entries.is_empty() {
        let s = device_px((size * 0.8) as f64, true) as f32;
        return match icon_for(path, s) {
            Some(px) => image(px, s, s, Fit::Contain).s(|st| st.radius(0)),
            None => view().s(|st| st.w(s).h(s).radius(6).bg("rgba(var(--ink),0.16)")),
        };
    }
    let gap = 2.0;
    let cell = device_px(((size - gap) / 2.0).floor() as f64, true) as f32;
    let icon = |e: Option<&Entry>| match e.and_then(|e| icon_for(&e.path, cell)) {
        Some(px) => image(px, cell, cell, Fit::Contain).s(|s| s.radius(0)),
        None => view().s(|s| s.w(cell).h(cell)),
    };
    column()
        .s(|s| s.gap(gap))
        .child(
            row()
                .s(|s| s.gap(gap))
                .child(icon(entries.first()))
                .child(icon(entries.get(1))),
        )
        .child(
            row()
                .s(|s| s.gap(gap))
                .child(icon(entries.get(2)))
                .child(icon(entries.get(3))),
        )
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

pub fn definition() -> Definition {
    define(
        Meta {
            kind: "folder-stack",
            name: "Stos folderu",
            description: "Folder na docku, domyślnie Pobrane: ikona pokazuje cztery najnowsze pliki, kliknięcie otwiera siatkę z najnowszymi. Przeciągnij pliki na ikonę, by przenieść je do folderu lub skopiować (jak w Eksploratorze). Kropka oznacza nowe pliki.",
            category: Category::Apps,
        },
        |ctx| {
            if ctx.get("seen").as_u64().unwrap_or(0) == 0 {
                ctx.set_quiet("seen", json!(now_ms()));
            }
            let id = ctx.instance_id().to_string();
            ctx.on_dispose(move || unfollow(&id));
        },
        |_, ctx, preview| {
            let path = folder_of(ctx);
            if !preview {
                // The setting may name another folder since the last render.
                let (id, p) = (ctx.instance_id().to_string(), path.clone());
                rt::set_timeout(0, move || follow(&id, &p));
            } else if LISTINGS.with(|l| !l.get().contains_key(&path)) {
                let p = path.clone();
                rt::set_timeout(0, move || refresh(&p));
            }
            let id = ctx.instance_id().to_string();
            let entries = listing(&path);
            let seen = ctx.get("seen").as_u64().unwrap_or(0);
            let fresh = entries.iter().filter(|e| e.time > seen).count();
            let size = ui::tile::height() as f32 - 6.0;
            let name = folder_name(&path);
            let total = entries.len();
            let tip_name = name.clone();
            let over = !preview && dragged_over(&id);
            let icon = view()
                .s(|s| s.relative())
                .child(preview_icon(&path, &entries[..entries.len().min(4)], size))
                .child((fresh > 0).then(|| {
                    view().s(|s| {
                        s.absolute()
                            .top(-3)
                            .right(-3)
                            .w(8)
                            .h(8)
                            .radius(4)
                            .bg(ui::BLUE)
                            .border_width(1)
                            .border_color("rgba(0,0,0,0.5)")
                    })
                }));
            let mut tile = Tile::new()
                .width(ui::tile::height() as f32)
                .padding(Sides::all(0.0))
                .style(Style::new().justify(Justify::Center))
                .preview(preview)
                .tip(&anchor_of(ctx), move || {
                    vec![
                        tip_name.clone(),
                        if fresh > 0 {
                            format!("{} · nowe: {fresh}", count_pl(total))
                        } else if total == 0 {
                            "Pusty folder".into()
                        } else {
                            count_pl(total)
                        },
                    ]
                })
                .child(if preview { icon } else { drop_feedback(&id, icon, over) });
            if preview {
                return tile.build();
            }
            let (c, p) = (ctx.clone(), path.clone());
            tile = tile.on_click(move || show_stack(&c, &p, true));
            if stack_flyout::open_for(&id) {
                tile = tile.background(&ui::tile::hover());
            }
            let mut el = tile.build();
            if over {
                // Files over the tile: it lights up in the accent, as a folder in Explorer does.
                el = el.s(|s| s.bg(accent(0.3)).border_color(accent(0.9)));
            }
            file_drop_zone(el, &id, &path)
        },
    )
    .config(|| obj(json!({ "path": "", "seen": 0 })))
    .settings(vec![
        Setting::folder("path", "Folder", "Pobrane (domyślnie)")
            .describe("Pliki przeciągnięte na ikonę trafiają do tego folderu."),
    ])
    .menu(|_: &(), ctx| {
        let path = folder_of(ctx);
        let (open, c, p) = (path.clone(), ctx.clone(), path.clone());
        let (c2, p2) = (ctx.clone(), path.clone());
        vec![vec![
            MenuItem::new("Pokaż zawartość", move || show_stack(&c, &p, false)).icon("folder"),
            MenuItem::new("Otwórz w Eksploratorze plików", move || launch(&open)).icon("folder"),
            MenuItem::new("Zmień folder…", move || {
                let (c, p) = (c2.clone(), p2.clone());
                // Once the menu is gone: the dialog is modal.
                rt::set_timeout(0, move || change_folder(&c, &p));
            })
            .icon("\u{E70F}"),
        ]]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, time: u64) -> Entry {
        Entry {
            path: format!("C:\\D\\{name}"),
            name: name.into(),
            dir: false,
            time,
        }
    }

    #[test]
    fn partial_downloads_stay_out() {
        assert!(is_temporary("film.mp4.crdownload"));
        assert!(is_temporary("setup.exe.PART"));
        assert!(is_temporary("~$raport.docx"));
        assert!(!is_temporary("raport.docx"));
        assert!(!is_temporary("partia.txt"));
    }

    #[test]
    fn newest_first_with_a_stable_order() {
        let list = newest(vec![entry("b", 5), entry("a", 9), entry("c", 5), entry("d", 1)], 3);
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("C:\\Users\\Ja\\Downloads"), "Downloads");
        assert_eq!(folder_name("C:\\Users\\Ja\\Downloads\\"), "Downloads");
        assert_eq!(folder_name("C:\\"), "C:");
        assert_eq!(count_pl(1), "1 element");
        assert_eq!(count_pl(22), "22 elementy");
    }

    #[test]
    fn reads_a_folder() {
        let dir = std::env::temp_dir().join(format!("wb-stack-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.zip.crdownload"), "b").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let mut names: Vec<String> = read_folder(&dir.to_string_lossy())
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        assert_eq!(names, ["a.txt", "sub"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Waits up to 5 s for `done` (the shell may move files on a thread of its own).
    fn eventually(done: impl Fn() -> bool) -> bool {
        for _ in 0..50 {
            if done() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        done()
    }

    /// The folder's own drop target decides as Explorer does: a file from the same drive moves,
    /// with Ctrl it is copied. Uses the shell on real temporary folders, so it runs on request:
    /// `cargo test drops_by_explorers_rules -- --ignored`.
    #[test]
    #[ignore]
    fn drops_by_explorers_rules() {
        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
        }
        let base = std::env::temp_dir().join(format!("wb-stack-drop-{}", std::process::id()));
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let (a, b) = (src.join("a.txt"), src.join("b.txt"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let folder = dst.to_string_lossy().into_owned();
        const LBUTTON: u32 = 0x1;
        const CONTROL: u32 = 0x8;
        const COPY: u32 = 1;
        const MOVE: u32 = 2;

        let (held, effect) = HeldDrop::enter(&folder, &[a.to_string_lossy().into_owned()], LBUTTON, (0, 0)).unwrap();
        assert_eq!(effect, MOVE, "the same drive moves");
        assert_eq!(held.over(LBUTTON | CONTROL, (0, 0)), COPY, "Ctrl copies");
        assert_eq!(held.over(LBUTTON, (0, 0)), MOVE);
        assert!(held.finish(LBUTTON, (0, 0)));
        assert!(eventually(|| dst.join("a.txt").exists() && !a.exists()), "a.txt moved");

        let (held, effect) =
            HeldDrop::enter(&folder, &[b.to_string_lossy().into_owned()], LBUTTON | CONTROL, (0, 0)).unwrap();
        assert_eq!(effect, COPY);
        assert!(held.finish(CONTROL, (0, 0)));
        assert!(eventually(|| dst.join("b.txt").exists()), "b.txt copied");
        assert!(b.exists(), "the copy leaves b.txt where it was");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn files_in_the_folder_already() {
        let paths = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(all_inside(
            &paths(&["C:\\Users\\Ja\\Downloads\\a.pdf"]),
            "C:\\Users\\Ja\\Downloads"
        ));
        assert!(all_inside(
            &paths(&[
                "c:\\users\\ja\\downloads\\a.pdf",
                "C:\\Users\\Ja\\Downloads\\Nowy folder"
            ]),
            "C:\\Users\\Ja\\Downloads\\"
        ));
        assert!(!all_inside(
            &paths(&["C:\\Users\\Ja\\Downloads\\a.pdf", "C:\\Users\\Ja\\Desktop\\b.pdf"]),
            "C:\\Users\\Ja\\Downloads"
        ));
        assert!(!all_inside(
            &paths(&["C:\\Users\\Ja\\Downloads\\sub\\a.pdf"]),
            "C:\\Users\\Ja\\Downloads"
        ));
        assert!(!all_inside(&[], "C:\\Users\\Ja\\Downloads"));
    }
}
