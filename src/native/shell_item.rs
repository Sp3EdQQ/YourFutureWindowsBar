//! Port of `src/native/shell-item.ts`: shell items read and acted on in-process, as Explorer does:
//! their properties (link target, AppUserModelID, display name), their context-menu verbs, known
//! folders. (`readUserValue` is in registry.rs.)

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, IPropertyStore, PROPERTYKEY, SHGetPropertyStoreFromParsingName,
};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMINVOKECOMMANDINFO, IContextMenu, IShellItem, KNOWN_FOLDER_FLAG, SHCreateItemFromParsingName,
    SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, HSTRING, PCSTR};

/// System.Link.TargetParsingPath: what a shortcut points at.
pub const PKEY_LINK_TARGET: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB9B4B3FC_2B51_4A42_B5D8_324146AFCF25),
    pid: 2,
};
/// System.AppUserModel.ID: the app identity the taskbar groups and matches by.
pub const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};
/// System.ItemNameDisplay: the name Explorer and Start show.
pub const PKEY_DISPLAY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC),
    pid: 10,
};

const VT_LPWSTR: u16 = 31;

/// The path of a known folder ("{6D809377-…}" is Program Files), or "" when Windows has none.
pub fn known_folder_path(id: &str) -> String {
    // GUID::from(&str) panics on a malformed one; check the 8-4-4-4-12 shape first.
    let hex = id.trim_matches(['{', '}']);
    let shape = hex.len() == 36
        && hex.char_indices().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    let Some(guid) = shape
        .then(|| u128::from_str_radix(&hex.replace('-', ""), 16).ok())
        .flatten()
        .map(GUID::from_u128)
    else {
        return String::new();
    };
    unsafe {
        match SHGetKnownFolderPath(&guid, KNOWN_FOLDER_FLAG(0), None) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

thread_local! {
    static PROGRAMS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// The program behind an AppUserModelID as the shell resolves it: an unnamed app's default ID is
/// its path with a known-folder prefix; a named ID resolves through its Start entry's link
/// target. Lower-cased; "" when the shell knows no program for it.
pub fn program_of_app_id(id: &str) -> String {
    if let Some(p) = PROGRAMS.with(|p| p.borrow().get(id).cloned()) {
        return p;
    }
    let program =
        if id.starts_with('{') && id.len() > 39 && id.as_bytes()[38] == b'}' && id.as_bytes().get(39) == Some(&b'\\') {
            let base = known_folder_path(&id[..38]);
            if base.is_empty() {
                String::new()
            } else {
                format!("{base}\\{}", &id[40..])
            }
        } else if id.len() > 2 && id.as_bytes()[1] == b':' && id.as_bytes().get(2) == Some(&b'\\') {
            id.to_string()
        } else {
            item_strings(&format!("shell:AppsFolder\\{id}"), &[PKEY_LINK_TARGET]).remove(0)
        }
        .to_lowercase();
    PROGRAMS.with(|p| {
        let mut p = p.borrow_mut();
        if p.len() > 256 {
            p.clear();
        }
        p.insert(id.to_string(), program.clone());
    });
    program
}

/// String properties of a shell item (a path or a shell: name), "" for the ones it lacks.
pub fn item_strings(path: &str, keys: &[PROPERTYKEY]) -> Vec<String> {
    let none = || keys.iter().map(|_| String::new()).collect();
    unsafe {
        let Ok(store) =
            SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(&HSTRING::from(path), None, GPS_DEFAULT)
        else {
            return none();
        };
        keys.iter()
            .map(|k| match store.GetValue(k) {
                Ok(v) if v.as_raw().Anonymous.Anonymous.vt == VT_LPWSTR => v.to_string(),
                _ => String::new(),
            })
            .collect()
    }
}

/// Runs a context-menu verb of a shell item ("taskbarunpin", "open", …) as Explorer's menu does.
pub fn invoke_verb(path: &str, verb: &str) -> bool {
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(path), None) else {
            return false;
        };
        let Ok(menu) = item.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject) else {
            return false;
        };
        let Ok(hmenu) = CreatePopupMenu() else { return false };
        // CMF_NORMAL, so the handlers add their verbs.
        let ok = menu.QueryContextMenu(hmenu, 0, 1, 0x7fff, 0).is_ok() && {
            let verb_c = std::ffi::CString::new(verb).unwrap_or_default();
            let info = CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd: HWND::default(),
                lpVerb: PCSTR(verb_c.as_ptr() as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            menu.InvokeCommand(&info).is_ok()
        };
        let _ = DestroyMenu(hmenu);
        ok
    }
}

/// One entry of shell:AppsFolder: what Start's "Wszystkie" lists.
#[derive(Clone, Debug, PartialEq)]
pub struct AppsFolderItem {
    /// The name Start shows.
    pub name: String,
    /// Its parsing name: an AppUserModelID ("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
    /// "MSEdge") or a known-folder path ("{6D809377-…}\\App\\app.exe"); shell:AppsFolder\<it>
    /// starts it and draws its icon.
    pub id: String,
}

/// Every app Start lists, desktop programs and Store apps alike: the items of shell:AppsFolder,
/// in the folder's order. Slow (a few hundred ms): call off the UI thread.
pub fn apps_folder_items() -> Vec<AppsFolderItem> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN,
        SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };
    fn name_of(item: &IShellItem, kind: SIGDN) -> String {
        unsafe {
            match item.GetDisplayName(kind) {
                Ok(p) => {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                }
                Err(_) => String::new(),
            }
        }
    }
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<_, IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, HANDLE::default())
        else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else {
            return out;
        };
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            let (name, id) = (name_of(&item, SIGDN_NORMALDISPLAY), name_of(&item, SIGDN_PARENTRELATIVEPARSING));
            if !name.is_empty() && !id.is_empty() {
                out.push(AppsFolderItem { name, id });
            }
        }
    }
    out
}

/// File names in `dir` with the extension `ext` ("lnk"), without folders.
pub fn list_files(dir: &str, ext: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| !t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.rsplit_once('.').is_some_and(|(_, x)| x.eq_ignore_ascii_case(ext)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_folders_and_ids() {
        assert!(!known_folder_path("{6D809377-6AF0-444B-8957-A3773F02200E}").is_empty());
        let notepad = program_of_app_id(&format!(
            "{}\\System32\\notepad.exe",
            std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())
        ));
        assert!(notepad.ends_with("notepad.exe"));
    }
}
