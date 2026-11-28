//! Folder stacks, after opentaskbar's DockStack: a folder on the dock (Pobrane by default) whose
//! icon previews its four newest items, 2×2, and whose flyout lists the newest ones; a dot marks
//! items that arrived since the flyout was last opened. Browsers' partial downloads stay out until
//! they are renamed to their real names. The folder is watched with FindFirstChangeNotification on
//! a thread of its own, and read again off the UI thread when it changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::UNIX_EPOCH;

use serde_json::{Map, Value, json};

use crate::menu::{Menu, MenuItem, show_dock_menu};
use crate::native::desktop::show_in_folder;
use crate::rt;
use crate::services::icons::icon_for;
use crate::services::windows::launch;
use crate::theme::{device_px, ui};
use crate::ui::store::Store;
use crate::ui::{Fit, Justify, Sides, Style, column, image, row, view};
use crate::util::{Unsub, plural_pl};
use crate::widgets::ui::Tile;
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, define};

/// How many entries the flyout lists (opentaskbar's StackEntryLimit).
const LISTED: usize = 16;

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

fn listing(path: &str) -> Vec<Entry> {
    LISTINGS.with(|l| l.get().get(path).cloned().unwrap_or_default())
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
fn count_pl(n: usize) -> String {
    format!("{n} {}", plural_pl(n, "element", "elementy", "elementów"))
}

/// Opens the flyout of the folder's newest items; what arrived is no longer new.
fn open_stack(ctx: &Ctx, path: &str) {
    ctx.set("seen", json!(now_ms()));
    let entries = listing(path);
    let total = entries.len();
    let rows: Vec<MenuItem> = entries
        .into_iter()
        .take(LISTED)
        .map(|e| {
            let (open, select) = (e.path.clone(), e.path.clone());
            MenuItem::new(&e.name, move || launch(&open))
                .image(icon_for(&e.path, 16.0))
                .icon_if(e.dir, "folder")
                .on_context_menu(move || {
                    show_in_folder(&select);
                })
        })
        .collect();
    let folder = path.to_string();
    let mut sections = Vec::new();
    if !rows.is_empty() {
        sections.push(rows);
    }
    sections.push(vec![
        MenuItem::new("Otwórz w Eksploratorze plików", move || launch(&folder)).icon("folder"),
    ]);
    show_dock_menu(Menu {
        id: Some(format!("stack:{}", ctx.instance_id())),
        title: folder_name(path),
        subtitle: if total == 0 {
            "Pusty folder".into()
        } else {
            count_pl(total)
        },
        image: icon_for(path, 28.0),
        sections,
        ..Default::default()
    });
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
            description: "Folder na docku, domyślnie Pobrane: ikona pokazuje cztery najnowsze pliki, kliknięcie otwiera ich listę. Kropka oznacza nowe pliki.",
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
            let entries = listing(&path);
            let seen = ctx.get("seen").as_u64().unwrap_or(0);
            let fresh = entries.iter().filter(|e| e.time > seen).count();
            let size = ui::tile::height() as f32 - 6.0;
            let name = folder_name(&path);
            let total = entries.len();
            let tip_name = name.clone();
            let mut tile = Tile::new()
                .width(ui::tile::height() as f32)
                .padding(Sides::all(0.0))
                .style(Style::new().justify(Justify::Center))
                .preview(preview)
                .tip(&format!("tip:{}:stack", ctx.instance_id()), move || {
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
                .child(
                    view()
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
                        })),
                );
            if !preview {
                let (c, p) = (ctx.clone(), path.clone());
                tile = tile.on_click(move || open_stack(&c, &p));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "path": "", "seen": 0 })))
    .settings(vec![
        Setting::text("path", "Folder", "Pobrane (domyślnie)", false)
            .describe("Pełna ścieżka folderu, np. C:\\Users\\Ja\\Dokumenty. Pusta: Pobrane."),
    ])
    .menu(|_: &(), ctx| {
        let path = folder_of(ctx);
        let (open, c, p) = (path.clone(), ctx.clone(), path.clone());
        vec![vec![
            MenuItem::new("Pokaż zawartość", move || open_stack(&c, &p)).icon("folder"),
            MenuItem::new("Otwórz w Eksploratorze plików", move || launch(&open)).icon("folder"),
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
}
