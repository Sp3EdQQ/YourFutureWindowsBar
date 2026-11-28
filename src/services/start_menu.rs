//! What the dock's own Start menu lists: every app (shell:AppsFolder, read off the UI thread and
//! kept a few minutes), the apps pinned to it (kept in the Start widget's config), the recent
//! files (shell:recent), the user's name, and the search over them.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::native::shell_item::{AppsFolderItem, PKEY_LINK_TARGET, apps_folder_items, item_strings};
use crate::rt;
use crate::services::launcher_shortcuts::{Shortcut, recent_items};
use crate::ui::image::Pixels;

/// One app of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub name: String,
    /// The AppsFolder parsing name (an AppUserModelID or a known-folder path).
    pub id: String,
    /// `name` folded for sorting and search ("Łódź" → "lodz").
    pub folded: String,
}

impl App {
    /// What starts it and what its icon is read from.
    pub fn path(&self) -> String {
        app_path(&self.id)
    }
    /// A Store app (its id is a package's AppUserModelID): no file to show, no "run as administrator".
    pub fn packaged(&self) -> bool {
        self.id.contains('!') && !self.id.contains('\\')
    }
}

pub fn app_path(id: &str) -> String {
    format!("shell:AppsFolder\\{id}")
}

/// What Windows 11 pins to Start on a new account (and what this PC's Start showed), in its order:
/// the menu's pins until the user changes them. Ids missing on this PC are left out.
const DEFAULT_PINS: &[&str] = &[
    "MSEdge",
    "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows",
    "Microsoft.WindowsStore_8wekyb3d8bbwe!App",
    "Microsoft.Windows.Photos_8wekyb3d8bbwe!App",
    "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
    "Microsoft.Paint_8wekyb3d8bbwe!App",
    "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
    "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
    "Microsoft.ScreenSketch_8wekyb3d8bbwe!App",
    "Microsoft.Windows.Explorer",
    "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
];

/// How long the app list is kept before the next open reads it again.
const APPS_FRESH: Duration = Duration::from_secs(120);

thread_local! {
    static APPS: RefCell<Rc<Vec<App>>> = RefCell::new(Rc::new(Vec::new()));
    static APPS_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static APPS_LOADING: Cell<bool> = const { Cell::new(false) };
    static RECENT: RefCell<Rc<Vec<Shortcut>>> = RefCell::new(Rc::new(Vec::new()));
    static RECENT_LOADING: Cell<bool> = const { Cell::new(false) };
    static USER: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Icons still to read, by path and logical size (read on the UI thread, a few per tick).
    static ICON_QUEUE: RefCell<VecDeque<(String, f32)>> = const { RefCell::new(VecDeque::new()) };
    static ICON_PUMP: Cell<bool> = const { Cell::new(false) };
    /// A shown list waits on the queue: read at full pace (else gently, beside the dock).
    static ICON_URGENT: Cell<bool> = const { Cell::new(false) };
}

/// "Łódź" → "lodz": lower case without the Polish (and the common Latin) diacritics, so "lodz"
/// finds it and it sorts under L.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ą' | 'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'ć' | 'č' | 'ç' => 'c',
            'ę' | 'é' | 'è' | 'ê' | 'ë' | 'ě' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ł' => 'l',
            'ń' | 'ñ' | 'ň' => 'n',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ś' | 'š' => 's',
            'ź' | 'ż' | 'ž' => 'z',
            'ú' | 'ù' | 'û' | 'ü' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            'ř' => 'r',
            'ť' => 't',
            'ď' => 'd',
            other => other,
        })
        .collect()
}

/// The letter an app is listed under in "Wszystkie": A–Z, or "#" for digits and symbols.
pub fn letter(app: &App) -> String {
    match app.folded.chars().next() {
        Some(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase().to_string(),
        Some(c) if c.is_alphabetic() => c.to_uppercase().to_string(),
        _ => "#".into(),
    }
}

/// Start lists documents and web links of the Programs folders too (read-me files, help, home
/// pages) and the uninstallers; the menu lists apps.
fn is_app(item: &AppsFolderItem) -> bool {
    let name = item.name.to_lowercase();
    if ["uninstall", "odinstaluj", "desinstalar"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        return false;
    }
    let id = item.id.to_lowercase();
    if id.starts_with("http:") || id.starts_with("https:") || id.starts_with("mailto:") {
        return false;
    }
    const DOCUMENTS: &[&str] = &[
        "txt", "pdf", "htm", "html", "chm", "url", "rtf", "md", "hlp", "ini", "log", "xml",
    ];
    let ext = id.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    id.contains('!') || !DOCUMENTS.contains(&ext)
}

/// The folder's items as the menu lists them: apps only, once each, by name.
pub fn to_apps(items: Vec<AppsFolderItem>) -> Vec<App> {
    let mut seen = HashSet::new();
    let mut apps: Vec<App> = items
        .into_iter()
        .filter(is_app)
        .filter(|i| seen.insert((i.name.to_lowercase(), i.id.to_lowercase())))
        .map(|i| App {
            folded: fold(&i.name),
            name: i.name,
            id: i.id,
        })
        .collect();
    apps.sort_by(|a, b| a.folded.cmp(&b.folded).then_with(|| a.name.cmp(&b.name)));
    apps
}

/// The apps read so far (empty until the first read is done).
pub fn apps() -> Rc<Vec<App>> {
    APPS.with(|a| a.borrow().clone())
}

pub fn apps_loaded() -> bool {
    APPS_AT.with(Cell::get).is_some()
}

/// Reads the app list again when it is older than a couple of minutes; `done` runs on the UI
/// thread when a new list is in.
pub fn refresh_apps(done: impl Fn() + 'static) {
    let fresh = APPS_AT.with(Cell::get).is_some_and(|t| t.elapsed() < APPS_FRESH);
    if fresh || APPS_LOADING.with(|l| l.replace(true)) {
        return;
    }
    rt::spawn(
        || to_apps(apps_folder_items()),
        move |list| {
            APPS_LOADING.with(|l| l.set(false));
            // An empty read (the shell not up yet) keeps what was there and is tried again.
            if list.is_empty() {
                return;
            }
            APPS_AT.with(|t| t.set(Some(Instant::now())));
            let changed = APPS.with(|a| *a.borrow().as_ref() != list);
            if changed {
                APPS.with(|a| *a.borrow_mut() = Rc::new(list));
                done();
            }
        },
    );
}

pub fn app_by_id(id: &str) -> Option<App> {
    apps().iter().find(|a| a.id.eq_ignore_ascii_case(id)).cloned()
}

// ---------------------------------------------------------------- pins

/// The pins stored in the (first) Start widget's config: None while the user has not changed them.
fn stored_pins() -> Option<Vec<String>> {
    crate::config::get(|c| {
        let w = c.widgets.iter().find(|w| w.kind == "start")?;
        let list = w.config.get("pins")?.as_array()?;
        Some(list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
    })
}

/// The pinned apps in their order, those installed on this PC.
pub fn pinned() -> Vec<App> {
    let all = apps();
    let ids: Vec<String> = stored_pins().unwrap_or_else(|| DEFAULT_PINS.iter().map(|s| s.to_string()).collect());
    ids.iter()
        .filter_map(|id| all.iter().find(|a| a.id.eq_ignore_ascii_case(id)).cloned())
        .collect()
}

pub fn is_pinned(id: &str) -> bool {
    pinned().iter().any(|a| a.id.eq_ignore_ascii_case(id))
}

fn save_pins(ids: Vec<String>) {
    crate::config::update(|c| {
        if let Some(w) = c.widgets.iter_mut().find(|w| w.kind == "start") {
            w.config.insert(
                "pins".into(),
                Value::Array(ids.into_iter().map(Value::String).collect()),
            );
        }
    });
    crate::config::save_config();
}

fn pinned_ids() -> Vec<String> {
    pinned().into_iter().map(|a| a.id).collect()
}

pub fn pin(id: &str) {
    let mut ids = pinned_ids();
    if !ids.iter().any(|i| i.eq_ignore_ascii_case(id)) {
        ids.push(id.to_string());
        save_pins(ids);
    }
}

pub fn unpin(id: &str) {
    let mut ids = pinned_ids();
    ids.retain(|i| !i.eq_ignore_ascii_case(id));
    save_pins(ids);
}

/// Moves a pin by `by` places (−1 left, +1 right, i32::MIN to the front).
pub fn move_pin(id: &str, by: i32) {
    let mut ids = pinned_ids();
    let Some(at) = ids.iter().position(|i| i.eq_ignore_ascii_case(id)) else {
        return;
    };
    let to = if by == i32::MIN {
        0
    } else {
        (at as i32 + by).clamp(0, ids.len() as i32 - 1) as usize
    };
    if to == at {
        return;
    }
    let item = ids.remove(at);
    ids.insert(to, item);
    save_pins(ids);
}

// ---------------------------------------------------------------- recent files

pub fn recent() -> Rc<Vec<Shortcut>> {
    RECENT.with(|r| r.borrow().clone())
}

/// Reads shell:recent again (each open); `done` runs on the UI thread when it changed.
pub fn refresh_recent(done: impl Fn() + 'static) {
    if RECENT_LOADING.with(|l| l.replace(true)) {
        return;
    }
    rt::spawn(
        || recent_items(12),
        move |list| {
            RECENT_LOADING.with(|l| l.set(false));
            let changed = RECENT.with(|r| *r.borrow().as_ref() != list);
            if changed {
                RECENT.with(|r| *r.borrow_mut() = Rc::new(list));
                done();
            }
        },
    );
}

// ---------------------------------------------------------------- the user

/// The account's full name as Start shows it ("Jan Kowalski"), else its user name.
pub fn user_name() -> String {
    if let Some(name) = USER.with(|u| u.borrow().clone()) {
        return name;
    }
    let login = std::env::var("USERNAME").unwrap_or_default();
    let name = full_name(&login).filter(|n| !n.trim().is_empty()).unwrap_or(login);
    USER.with(|u| *u.borrow_mut() = Some(name.clone()));
    name
}

fn full_name(login: &str) -> Option<String> {
    use windows::Win32::NetworkManagement::NetManagement::{NetApiBufferFree, NetUserGetInfo, USER_INFO_10};
    use windows::core::{HSTRING, PCWSTR};
    let user = HSTRING::from(login);
    let mut buf: *mut u8 = std::ptr::null_mut();
    unsafe {
        if NetUserGetInfo(PCWSTR::null(), &user, 10, &mut buf) != 0 || buf.is_null() {
            return None;
        }
        let info = &*(buf as *const USER_INFO_10);
        let name = info.usri10_full_name.to_string().ok();
        let _ = NetApiBufferFree(Some(buf as *const _));
        name
    }
}

/// "JK" from "Jan Kowalski", "J" from "jan".
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

// ---------------------------------------------------------------- search

/// How well `name` (folded) answers `query` (folded): 0 starts with it, 1 a word starts with it,
/// 2 the words' initials start with it ("vsc" → Visual Studio Code), 3 it is inside; None not at all.
pub fn rank(folded: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return None;
    }
    if folded.starts_with(query) {
        return Some(0);
    }
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| w.starts_with(query)) {
        return Some(1);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if query.chars().count() >= 2 && initials.starts_with(query) {
        return Some(2);
    }
    folded.contains(query).then_some(3)
}

/// The apps that answer `query`, best first.
pub fn search_apps(query: &str, limit: usize) -> Vec<App> {
    let q = fold(query.trim());
    let mut hits: Vec<(u8, App)> = apps()
        .iter()
        .filter_map(|a| rank(&a.folded, &q).map(|r| (r, a.clone())))
        .collect();
    hits.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb)
            .then(a.name.chars().count().cmp(&b.name.chars().count()))
            .then_with(|| a.folded.cmp(&b.folded))
    });
    hits.into_iter().take(limit).map(|(_, a)| a).collect()
}

/// The recent files that answer `query`, newest first.
pub fn search_recent(query: &str, limit: usize) -> Vec<Shortcut> {
    let q = fold(query.trim());
    recent()
        .iter()
        .filter(|s| rank(&fold(&s.name), &q).is_some())
        .take(limit)
        .cloned()
        .collect()
}

/// `%`-encoding of a URI query value (UTF-8, unreserved characters kept).
pub fn uri_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Explorer's search of the user's folders for `query` (search-ms:).
pub fn search_files_uri(query: &str) -> String {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    format!(
        "search-ms:displayname={}&crumb=location:{}&query={}",
        uri_encode(&format!("Wyniki wyszukiwania: {query}")),
        uri_encode(&home),
        uri_encode(query)
    )
}

pub fn search_web_uri(query: &str) -> String {
    format!("https://www.google.com/search?q={}", uri_encode(query))
}

/// The program a desktop app starts (its shortcut's target), "" for Store apps and unknowns.
pub fn program_of(app: &App) -> String {
    if app.packaged() {
        return String::new();
    }
    let program = crate::native::shell_item::program_of_app_id(&app.id);
    if !program.is_empty() {
        return program;
    }
    item_strings(&app.path(), &[PKEY_LINK_TARGET]).remove(0)
}

// ---------------------------------------------------------------- icons

/// The icon of `path` at `size` when it has been read; otherwise it is queued and read a few at a
/// time on later ticks (`ready` runs after each batch), so opening the menu never waits on the
/// shell for a hundred icons at once.
pub fn icon(path: &str, size: f32, ready: fn()) -> Option<Rc<Pixels>> {
    if let Some(hit) = crate::services::icons::cached_icon(path, size) {
        return hit;
    }
    ICON_URGENT.with(|u| u.set(true));
    queue_icon(path, size, ready);
    None
}

/// Queues an icon to read on a later tick (no-op when it is read or queued already).
pub fn queue_icon(path: &str, size: f32, ready: fn()) {
    if crate::services::icons::cached_icon(path, size).is_some() {
        return;
    }
    ICON_QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if !q.iter().any(|(p, s)| p == path && *s == size) {
            q.push_back((path.to_string(), size));
        }
    });
    if !ICON_PUMP.with(|p| p.replace(true)) {
        rt::set_timeout(0, move || pump_icons(ready));
    }
}

/// Reads queued icons for a few ms, then yields, in the order asked (a list asks top down): about
/// two thirds of the frames while a shown list waits, a small share in the background.
fn pump_icons(ready: fn()) {
    let urgent = ICON_URGENT.with(Cell::get);
    let (budget, pause) = if urgent { (10, 16) } else { (4, 48) };
    let start = Instant::now();
    let mut read = 0;
    while start.elapsed() < Duration::from_millis(budget) {
        let Some((path, size)) = ICON_QUEUE.with(|q| q.borrow_mut().pop_front()) else {
            break;
        };
        let _ = crate::services::icons::icon_for(&path, size);
        read += 1;
    }
    if read > 0 {
        ready();
    }
    if ICON_QUEUE.with(|q| q.borrow().is_empty()) {
        ICON_PUMP.with(|p| p.set(false));
        ICON_URGENT.with(|u| u.set(false));
    } else {
        rt::set_timeout(pause, move || pump_icons(ready));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, id: &str) -> AppsFolderItem {
        AppsFolderItem {
            name: name.into(),
            id: id.into(),
        }
    }

    #[test]
    fn folds_polish_letters() {
        assert_eq!(fold("Łódź Żółć"), "lodz zolc");
        assert_eq!(fold("Zażółć gęślą jaźń"), "zazolc gesla jazn");
    }

    #[test]
    fn ranks_matches() {
        assert_eq!(rank("visual studio code", "vis"), Some(0));
        assert_eq!(rank("visual studio code", "stu"), Some(1));
        assert_eq!(rank("visual studio code", "vsc"), Some(2));
        assert_eq!(rank("visual studio code", "dio"), Some(3));
        assert_eq!(rank("visual studio code", "xyz"), None);
        assert_eq!(rank("notatnik", ""), None);
    }

    #[test]
    fn keeps_apps_only() {
        let apps = to_apps(vec![
            item("Notatnik", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            item(
                "Odinstaluj Foo",
                "{6D809377-6AF0-444B-8957-A3773F02200E}\\Foo\\uninstall.exe",
            ),
            item("Foo — strona", "https://foo.example"),
            item("Foo czytaj", "{6D809377-6AF0-444B-8957-A3773F02200E}\\Foo\\readme.txt"),
            item("Foo", "{6D809377-6AF0-444B-8957-A3773F02200E}\\Foo\\foo.exe"),
            item("Łatka", "Latka"),
            item("7-Zip", "7zip"),
            item("Foo", "{6D809377-6AF0-444B-8957-A3773F02200E}\\Foo\\foo.exe"),
        ]);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["7-Zip", "Foo", "Łatka", "Notatnik"]);
        assert_eq!(letter(&apps[0]), "#");
        assert_eq!(letter(&apps[2]), "L");
        assert!(apps[3].packaged() && !apps[1].packaged());
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(uri_encode("a b&ł"), "a%20b%26%C5%82");
        assert_eq!(initials("Jan Kowalski"), "JK");
        assert_eq!(initials("jan"), "J");
    }
}
