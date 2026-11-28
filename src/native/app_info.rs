//! Ports of `src/native/app-id.ts`, `version-info.ts` and `system-menu.ts`: who a window belongs to
//! and how the taskbar names it, and its system menu.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SetForegroundWindow, WM_SYSCOMMAND};
use windows::core::{GUID, HSTRING};

/// PKEY_AppUserModel_ID: {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};
const VT_LPWSTR: u16 = 31;

/// A window's AppUserModelID as the taskbar reads it (its property store), or "" when it has none.
/// ApplicationFrameHost sets it on every Store app frame, minimized ones included.
pub fn window_app_id(hwnd: HWND) -> String {
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<_, IPropertyStore>(hwnd) else {
            return String::new();
        };
        let Ok(value) = store.GetValue(&PKEY_APP_USER_MODEL_ID) else {
            return String::new();
        };
        // The wrapper clears the PROPVARIANT when dropped.
        if value.as_raw().Anonymous.Anonymous.vt != VT_LPWSTR {
            return String::new();
        }
        value.to_string()
    }
}

thread_local! {
    static DESCRIPTIONS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

fn query(block: &[u8], path: &str) -> Option<(*const u16, u32)> {
    let mut out: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe {
        VerQueryValueW(
            block.as_ptr() as *const c_void,
            &HSTRING::from(path),
            &mut out,
            &mut len,
        )
    }
    .as_bool();
    (ok && !out.is_null() && len > 0).then_some((out as *const u16, len))
}

/// A program's name as Windows shows it on the taskbar: the FileDescription in its version resource
/// ("Google Chrome", not "chrome"); "" without one.
pub fn file_description(exe: &str) -> String {
    let key = exe.to_lowercase();
    if let Some(hit) = DESCRIPTIONS.with(|d| d.borrow().get(&key).cloned()) {
        return hit;
    }
    let mut name = String::new();
    unsafe {
        let path = HSTRING::from(exe);
        let size = GetFileVersionInfoSizeW(&path, None);
        if size > 0 {
            let mut block = vec![0u8; size as usize];
            if GetFileVersionInfoW(&path, 0, size, block.as_mut_ptr() as *mut c_void).is_ok() {
                // The first language/code page the file declares, then the usual US English ones.
                let mut languages = Vec::new();
                if let Some((at, len)) = query(&block, "\\VarFileInfo\\Translation")
                    && len >= 4
                {
                    let lang = *at;
                    let page = *at.add(1);
                    languages.push(format!("{lang:04x}{page:04x}"));
                }
                languages.push("040904b0".into());
                languages.push("040904e4".into());
                for language in languages {
                    let Some((at, len)) = query(&block, &format!("\\StringFileInfo\\{language}\\FileDescription"))
                    else {
                        continue;
                    };
                    // VerQueryValueW gives the length in characters, terminator included.
                    let units = std::slice::from_raw_parts(at, len as usize);
                    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                    name = String::from_utf16_lossy(&units[..end]).trim().to_string();
                    if !name.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    DESCRIPTIONS.with(|d| {
        let mut d = d.borrow_mut();
        if d.len() > 512 {
            d.clear();
        }
        d.insert(key, name.clone());
    });
    name
}

/// Undocumented but stable since Windows 95: the window opens its system menu at the point.
const WM_POPUPSYSTEMMENU: u32 = 0x0313;
pub const SC_MINIMIZE: usize = 0xf020;
pub const SC_RESTORE: usize = 0xf120;
pub const SC_CLOSE: usize = 0xf060;

/// Shift+right-click on a one-window taskbar button: the window comes forward and shows its own
/// system menu at `x`,`y` (physical screen px).
pub fn popup_system_menu(hwnd: HWND, x: i32, y: i32) -> bool {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let lparam = ((y & 0xffff) << 16) | (x & 0xffff);
        PostMessageW(hwnd, WM_POPUPSYSTEMMENU, WPARAM(0), LPARAM(lparam as isize)).is_ok()
    }
}

/// A system menu command (Restore, Minimize, Close), as the taskbar's group menu sends it.
pub fn sys_command(hwnd: HWND, command: usize) -> bool {
    unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(command), LPARAM(0)).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notepad_is_described() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let name = file_description(&format!("{root}\\System32\\notepad.exe"));
        assert!(!name.is_empty());
    }
}
