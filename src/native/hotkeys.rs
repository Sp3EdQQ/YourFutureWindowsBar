//! System-wide keyboard shortcuts (RegisterHotKey) on a message-only window of the UI thread,
//! and their text form ("Ctrl+Alt+D") as the settings store and show them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HMENU, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
    WNDCLASSW,
};
use windows::core::w;

/// A key with its modifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Combo {
    pub vk: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

/// The keys a shortcut can end with, by name.
const NAMED: &[(u32, &str)] = &[
    (0x20, "Spacja"),
    (0x0D, "Enter"),
    (0x09, "Tab"),
    (0x08, "Backspace"),
    (0x2E, "Delete"),
    (0x2D, "Insert"),
    (0x24, "Home"),
    (0x23, "End"),
    (0x21, "PageUp"),
    (0x22, "PageDown"),
    (0x25, "Left"),
    (0x26, "Up"),
    (0x27, "Right"),
    (0x28, "Down"),
    (0x2C, "PrtSc"),
    (0x13, "Pause"),
    (0xBD, "-"),
    (0xBB, "="),
    (0xBC, ","),
    (0xBE, "."),
    (0xBF, "/"),
    (0xBA, ";"),
    (0xDE, "'"),
    (0xDB, "["),
    (0xDD, "]"),
    (0xDC, "\\"),
    (0xC0, "`"),
];

/// "D", "5", "F5", "Num 5", "Spacja"…; None for keys a shortcut cannot use (modifiers, Esc).
pub fn key_name(vk: u32) -> Option<String> {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).map(String::from),
        0x60..=0x69 => Some(format!("Num {}", vk - 0x60)),
        0x70..=0x87 => Some(format!("F{}", vk - 0x6F)),
        _ => NAMED.iter().find(|(k, _)| *k == vk).map(|(_, n)| n.to_string()),
    }
}

fn key_from_name(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    if upper.len() == 1 {
        let c = upper.as_bytes()[0];
        if c.is_ascii_alphanumeric() {
            return Some(u32::from(c));
        }
    }
    if let Some(n) = upper.strip_prefix("NUM ").and_then(|n| n.parse::<u32>().ok()) {
        return (n <= 9).then_some(0x60 + n);
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    NAMED
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(name))
        .map(|(k, _)| *k)
}

impl Combo {
    /// "Ctrl+Alt+Shift+Win+D".
    pub fn text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (on, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if on {
                parts.push(name.into());
            }
        }
        parts.push(key_name(self.vk).unwrap_or_default());
        parts.join("+")
    }

    /// The reverse of `text`; None for anything else (and for "").
    pub fn parse(text: &str) -> Option<Combo> {
        let mut combo = Combo::default();
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        // "Ctrl++" ends with the "+" key? Not a key here: "=" carries it.
        let (key, mods) = parts.split_last()?;
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" => combo.ctrl = true,
                "alt" => combo.alt = true,
                "shift" => combo.shift = true,
                "win" => combo.win = true,
                _ => return None,
            }
        }
        combo.vk = key_from_name(key)?;
        Some(combo)
    }

    /// A shortcut worth taking over the whole system: a modifier other than Shift alone, or a
    /// function key.
    pub fn usable(&self) -> bool {
        (0x70..=0x87).contains(&self.vk) || self.ctrl || self.alt || self.win
    }
}

thread_local! {
    static WINDOW: RefCell<Option<HWND>> = const { RefCell::new(None) };
    static HANDLERS: RefCell<HashMap<i32, Rc<dyn Fn()>>> = RefCell::new(HashMap::new());
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY {
        let handler = HANDLERS.with(|h| h.borrow().get(&(wp.0 as i32)).cloned());
        if let Some(f) = handler {
            crate::rt::guard("hotkey", || f());
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn window() -> Option<HWND> {
    if let Some(hwnd) = WINDOW.with(|w| *w.borrow()) {
        return Some(hwnd);
    }
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("WindowsBarRs.Hotkeys"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("WindowsBarRs.Hotkeys"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            HMENU::default(),
            HINSTANCE(instance.0),
            None,
        )
        .ok()?
    };
    WINDOW.with(|w| *w.borrow_mut() = Some(hwnd));
    Some(hwnd)
}

/// Drops every shortcut, then takes each of `list`; returns the ones Windows refused (another
/// program has them).
pub fn set_hotkeys(list: Vec<(Combo, Rc<dyn Fn()>)>) -> Vec<Combo> {
    let Some(hwnd) = window() else {
        return list.into_iter().map(|(c, _)| c).collect();
    };
    let old: Vec<i32> = HANDLERS.with(|h| h.borrow_mut().drain().map(|(id, _)| id).collect());
    for id in old {
        let _ = unsafe { UnregisterHotKey(hwnd, id) };
    }
    let mut refused = Vec::new();
    for (i, (combo, f)) in list.into_iter().enumerate() {
        let id = i as i32 + 1;
        let mut mods = MOD_NOREPEAT;
        for (on, m) in [
            (combo.ctrl, MOD_CONTROL),
            (combo.alt, MOD_ALT),
            (combo.shift, MOD_SHIFT),
            (combo.win, MOD_WIN),
        ] {
            if on {
                mods |= m;
            }
        }
        if unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods.0), combo.vk) }.is_ok() {
            HANDLERS.with(|h| h.borrow_mut().insert(id, f));
        } else {
            refused.push(combo);
        }
    }
    refused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip() {
        for text in [
            "Ctrl+Alt+D",
            "Alt+Spacja",
            "Ctrl+Shift+Win+F12",
            "Ctrl+Num 5",
            "Win+.",
            "F9",
        ] {
            let combo = Combo::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(combo.text(), text);
        }
        assert_eq!(Combo::parse("ctrl+alt+d").map(|c| c.text()), Some("Ctrl+Alt+D".into()));
        assert_eq!(Combo::parse(""), None);
        assert_eq!(Combo::parse("Hyper+D"), None);
        assert!(!Combo::parse("Shift+A").unwrap().usable());
        assert!(Combo::parse("F9").unwrap().usable());
    }
}
