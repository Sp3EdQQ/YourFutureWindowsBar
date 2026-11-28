//! Port of `src/services/launcher-shortcuts.ts`: shortcut lists read where the shell keeps them:
//! the Recent folder (shell:recent, what Explorer's "Ostatnie" and the jump lists show) and the two
//! Start menu Programs folders.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::native::shell_item::{PKEY_LINK_TARGET, item_strings, known_folder_path, list_files};

const FOLDERID_RECENT: &str = "{AE50C081-EBD2-438A-8655-8A092E34987A}";
const FOLDERID_PROGRAMS: &str = "{A77F5D77-2E2B-44C3-A6A2-ABA601054A51}";
const FOLDERID_COMMON_PROGRAMS: &str = "{0139D44E-6AFE-49F2-8690-3DAFCAE6FFB8}";

#[derive(Clone, Debug, PartialEq)]
pub struct Shortcut {
    /// The .lnk itself: what Explorer and Start open (ShellExecute).
    pub path: String,
    /// Its name as the shell shows it (the file name without .lnk).
    pub name: String,
    /// What it points at, "" for shell items without a file path.
    pub target: String,
    /// Last write time, ms since the epoch.
    pub modified: f64,
}

thread_local! {
    static TARGETS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static START: RefCell<Option<(Instant, Vec<Shortcut>)>> = const { RefCell::new(None) };
}

fn target_of(lnk: &str) -> String {
    if let Some(t) = TARGETS.with(|t| t.borrow().get(lnk).cloned()) {
        return t;
    }
    let target = item_strings(lnk, &[PKEY_LINK_TARGET]).remove(0);
    TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        if t.len() > 512 {
            t.clear();
        }
        t.insert(lnk.to_string(), target.clone());
    });
    target
}

/// Node's `path.win32.basename`: the last part of a path, "" for a drive root.
pub fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let last = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    if last.len() == 2 && last.ends_with(':') {
        ""
    } else {
        last
    }
}

/// "C:\…" or "\\server\…": a file or folder, not a URI shortcut.
fn is_file_path(target: &str) -> bool {
    let b = target.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\') || target.starts_with("\\\\")
}

/// "Report (2)" → "Report": the copy number Explorer adds to a second shortcut of the same name.
fn strip_copy_number(name: &str) -> &str {
    if let Some(open) = name.rfind(" (")
        && let Some(inner) = name[open + 2..].strip_suffix(')')
        && !inner.is_empty()
        && inner.bytes().all(|c| c.is_ascii_digit())
    {
        return &name[..open];
    }
    name
}

fn without_lnk(name: &str) -> &str {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".lnk") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn modified_ms(path: &str) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// The newest items of shell:recent, newest first.
pub fn recent_items(limit: usize) -> Vec<Shortcut> {
    let dir = known_folder_path(FOLDERID_RECENT);
    if dir.is_empty() {
        return Vec::new();
    }
    let mut items: Vec<Shortcut> = list_files(&dir, "lnk")
        .into_iter()
        .map(|n| {
            let path = format!("{dir}\\{n}");
            Shortcut {
                modified: modified_ms(&path),
                name: without_lnk(&n).to_string(),
                path,
                target: String::new(),
            }
        })
        .collect();
    items.sort_by(|a, b| b.modified.total_cmp(&a.modified));
    // Files and folders only, once each, as Explorer's "Ostatnie" lists them (not URI shortcuts
    // such as ms-screenclip: that apps also drop there).
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items.into_iter().take(limit * 6) {
        let target = target_of(&item.path);
        if !is_file_path(&target) || !seen.insert(target.to_lowercase()) {
            continue;
        }
        let base = basename(&target);
        let name = if base.is_empty() {
            strip_copy_number(&item.name).to_string()
        } else {
            base.to_string()
        };
        out.push(Shortcut { name, target, ..item });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Uninstallers are not apps to start (English, the original's Portuguese, and Polish names).
fn is_uninstaller(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["uninstall", "desinstalar", "odinstaluj"]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// A name with a 2–4 letter extension ("x.txt"): not a folder to walk into.
fn has_extension(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        (2..=4).contains(&ext.len()) && ext.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

fn walk(dir: &str, depth: u32, list: &mut Vec<Shortcut>, seen: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = format!("{dir}\\{name}");
        if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".lnk") {
            let base = without_lnk(&name).to_string();
            if is_uninstaller(&base) || !seen.insert(base.to_lowercase()) {
                continue;
            }
            list.push(Shortcut {
                path,
                name: base,
                target: String::new(),
                modified: 0.0,
            });
        } else if depth < 3 && !has_extension(&name) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&path, depth + 1, list, seen);
        }
    }
}

/// Every shortcut of the Start menu (user and all-users Programs folders), cached for a minute.
pub fn start_menu_shortcuts() -> Vec<Shortcut> {
    if let Some(list) = START.with(|s| {
        s.borrow()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(60))
            .map(|(_, l)| l.clone())
    }) {
        return list;
    }
    let mut list = Vec::new();
    let mut seen = HashSet::new();
    for id in [FOLDERID_PROGRAMS, FOLDERID_COMMON_PROGRAMS] {
        let dir = known_folder_path(id);
        if !dir.is_empty() {
            walk(&dir, 0, &mut list, &mut seen);
        }
    }
    list.sort_by_key(|s| s.name.to_lowercase());
    START.with(|s| *s.borrow_mut() = Some((Instant::now(), list.clone())));
    list
}

/// The Start shortcut that starts `program` (an exe path, compared case-insensitively), if any.
pub fn shortcut_for(program: &str) -> Option<Shortcut> {
    let wanted = program.to_lowercase();
    start_menu_shortcuts();
    START.with(|s| {
        let mut s = s.borrow_mut();
        let (_, list) = s.as_mut()?;
        for sc in list.iter_mut() {
            if sc.target.is_empty() {
                sc.target = target_of(&sc.path);
            }
            if sc.target.to_lowercase() == wanted {
                return Some(sc.clone());
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert_eq!(basename("C:\\Users\\a\\doc.txt"), "doc.txt");
        assert_eq!(basename("C:\\Users\\a\\"), "a");
        assert_eq!(basename("C:\\"), "");
        assert_eq!(basename("\\\\server\\share"), "share");
        assert_eq!(strip_copy_number("Raport (2)"), "Raport");
        assert_eq!(strip_copy_number("Raport (x)"), "Raport (x)");
        assert_eq!(without_lnk("Notatnik.LNK"), "Notatnik");
        assert!(is_file_path("c:\\a") && is_file_path("\\\\srv\\x") && !is_file_path("ms-screenclip:"));
        assert!(is_uninstaller("Odinstaluj Foo") && is_uninstaller("Uninstall Bar") && !is_uninstaller("Foo"));
        assert!(has_extension("readme.txt") && !has_extension("Accessories") && !has_extension("Node.js v20.1"));
    }

    #[test]
    fn reads_the_start_menu() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let list = start_menu_shortcuts();
        assert!(
            list.iter()
                .all(|s| !s.name.is_empty() && s.path.to_lowercase().ends_with(".lnk"))
        );
        let _ = recent_items(5);
    }
}
