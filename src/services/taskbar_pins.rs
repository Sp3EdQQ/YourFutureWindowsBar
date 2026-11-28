//! Port of `src/services/taskbar-pins.ts`: the apps pinned to the Windows taskbar, in its order,
//! read from where Explorer keeps them: the shortcuts in "User Pinned\TaskBar", ordered as the
//! Taskband Favorites value lists them, plus Store apps pinned by AppUserModelID.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use crate::native::registry::{read_user_binary, read_user_dword};
use crate::native::shell_events::{WatchId, on_watch_change};
use crate::native::shell_item::{
    PKEY_APP_USER_MODEL_ID, PKEY_DISPLAY_NAME, PKEY_LINK_TARGET, invoke_verb, item_strings, known_folder_path,
    list_files,
};
use crate::services::windows::app_id_key;
use crate::ui::store::Store;

#[derive(Clone, Debug, PartialEq)]
pub struct TaskbarPin {
    /// What the taskbar starts: the pinned .lnk or shell:AppsFolder\<AUMID>.
    pub path: String,
    /// The taskbar's identity for it: its AppUserModelID key, or the lower-cased target program.
    pub key: String,
    /// The lower-cased target program, which windows without an AppUserModelID are matched by.
    pub program: String,
    /// Program the icon is read from.
    pub exe: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pins {
    pub items: Vec<TaskbarPin>,
    pub loaded: bool,
}

thread_local! {
    pub static TASKBAR_PINS: Store<Pins> = Store::default();
    static STAMP: RefCell<Option<String>> = const { RefCell::new(None) };
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

pub fn taskbar_pins() -> Pins {
    TASKBAR_PINS.with(|p| p.get().clone())
}

const TASKBAND: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband";

/// Where Explorer keeps the pinned shortcuts: under the Roaming AppData known folder, as Explorer
/// itself resolves it (the original reads %APPDATA%, the same folder unless the variable is changed).
fn pinned_dir() -> String {
    let mut base = known_folder_path("{3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}");
    if base.is_empty() {
        base = std::env::var("APPDATA").unwrap_or_default();
    }
    format!("{base}\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar")
}

/// Byte offset of `text` (UTF-16) in the Favorites value: the pins' order.
fn offset_in(blob: &[u8], text: &str) -> usize {
    let needle: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    if needle.is_empty() || needle.len() > blob.len() {
        return usize::MAX;
    }
    blob.windows(needle.len())
        .position(|w| w == needle.as_slice())
        .unwrap_or(usize::MAX)
}

/// "<package family>!<app>": [\w.-]+ _ 13 [a-z0-9] ! [\w.-]+, found from `start` in `chars`.
fn find_aumid(chars: &[char], start: usize) -> Option<(usize, usize)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-';
    let mut i = start;
    while i < chars.len() {
        if !word(chars[i]) {
            i += 1;
            continue;
        }
        let begin = i;
        while i < chars.len() && word(chars[i]) {
            i += 1;
        }
        // The run must end in "_<13 lowercase alnum>" right before a '!'.
        if i < chars.len() && chars[i] == '!' && i - begin > 14 && chars[i - 14] == '_' {
            let family_ok = chars[i - 13..i]
                .iter()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase());
            let mut j = i + 1;
            while j < chars.len() && word(chars[j]) {
                j += 1;
            }
            if family_ok && j > i + 1 {
                return Some((begin, j));
            }
        }
    }
    None
}

/// Store apps pinned by AppUserModelID: "<package family>!<app>" strings in the Favorites value.
fn packaged_pins(blob: &[u8]) -> Vec<(usize, String, String)> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for odd in [0usize, 1] {
        let chars: Vec<char> = blob[odd.min(blob.len())..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[a, b]| char::from_u32((*a as u32) | ((*b as u32) << 8)).unwrap_or('\u{fffd}'))
            .collect();
        let mut from = 0;
        while let Some((begin, end)) = find_aumid(&chars, from) {
            from = end;
            // The PIDL bytes before the ID can read as letters too: the shell confirms the real ID.
            for cut in 0..4 {
                if begin + cut >= end {
                    break;
                }
                let id: String = chars[begin + cut..end].iter().collect();
                if seen.contains(&id) {
                    break;
                }
                let name = item_strings(&format!("shell:AppsFolder\\{id}"), &[PKEY_DISPLAY_NAME]).remove(0);
                if name.is_empty() {
                    continue;
                }
                seen.insert(id.clone());
                found.push((odd + 2 * (begin + cut), id, name));
                break;
            }
        }
    }
    found
}

fn read_pins() -> Vec<TaskbarPin> {
    let favorites = read_user_binary(TASKBAND, "Favorites").unwrap_or_default();
    let dir = pinned_dir();
    let mut pins: Vec<(usize, TaskbarPin)> = Vec::new();
    for file in list_files(&dir, "lnk") {
        let path = format!("{dir}\\{file}");
        let mut props = item_strings(&path, &[PKEY_LINK_TARGET, PKEY_APP_USER_MODEL_ID]);
        let app_id = props.pop().unwrap_or_default();
        let target = props.pop().unwrap_or_default();
        let program = if target.is_empty() {
            path.to_lowercase()
        } else {
            target.to_lowercase()
        };
        pins.push((
            offset_in(&favorites, &file),
            TaskbarPin {
                key: if app_id.is_empty() {
                    program.clone()
                } else {
                    app_id_key(&app_id)
                },
                program,
                exe: if target.is_empty() { path.clone() } else { target },
                name: file[..file.len() - 4].to_string(),
                path,
            },
        ));
    }
    for (at, id, name) in packaged_pins(&favorites) {
        let path = format!("shell:AppsFolder\\{id}");
        pins.push((
            at,
            TaskbarPin {
                key: app_id_key(&id),
                program: path.to_lowercase(),
                exe: path.clone(),
                name,
                path,
            },
        ));
    }
    pins.sort_by_key(|(at, _)| *at);
    pins.into_iter().map(|(_, p)| p).collect()
}

/// Explorer bumps FavoritesChanges on every pin, unpin and reorder.
fn favorites_stamp() -> String {
    read_user_dword(TASKBAND, "FavoritesChanges")
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn tick() {
    let next = favorites_stamp();
    if STAMP.with(|s| s.borrow().as_deref() == Some(next.as_str())) && taskbar_pins().loaded {
        return;
    }
    let items = read_pins();
    STAMP.with(|s| *s.borrow_mut() = Some(next));
    TASKBAR_PINS.with(|p| {
        p.update_if_changed(|p| {
            p.items = items;
            p.loaded = true;
        })
    });
}

/// "Odepnij od paska zadań": Windows' own verb on the pinned shortcut (or Store app).
pub fn unpin_from_taskbar(pin: &TaskbarPin) -> bool {
    let ok = invoke_verb(&pin.path, "taskbarunpin");
    STAMP.with(|s| *s.borrow_mut() = None);
    TASKBAR_PINS.with(|p| p.update_if_changed(|p| p.loaded = false));
    tick();
    ok
}

/// Reads the pins now and whenever Explorer writes them (Taskband and the pinned shortcuts'
/// folder change notifications); nothing is polled.
pub fn watch_taskbar_pins() {
    if WATCHING.with(|w| w.replace(true)) {
        return;
    }
    crate::rt::guard("taskbar-pins", tick);
    std::mem::forget(on_watch_change(
        &[WatchId::Taskband, WatchId::Pinned],
        || {
            crate::rt::guard("taskbar-pins", tick);
        },
        150,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_store_ids_and_offsets() {
        let text = "xx Microsoft.WindowsCalculator_8wekyb3d8bbwe!App yy";
        let chars: Vec<char> = text.chars().collect();
        let (b, e) = find_aumid(&chars, 0).unwrap();
        assert_eq!(
            chars[b..e].iter().collect::<String>(),
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
        let blob: Vec<u8> = "ab Chrome.lnk".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(offset_in(&blob, "Chrome.lnk"), 6);
        assert_eq!(offset_in(&blob, "Edge.lnk"), usize::MAX);
    }
}
