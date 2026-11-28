//! The displays (EnumDisplayMonitors): bounds, work areas, scale; and a plain Win32 popup menu at
//! the pointer, for windows the dock's own menus do not open beside (they open at the main dock).

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
};
use windows::core::PCWSTR;

use super::wide::{encode_wide, pcwstr};
use super::win32::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    /// The whole display, physical px.
    pub bounds: Rect,
    /// Less the taskbars and AppBars on it.
    pub work: Rect,
    /// Physical px per logical px.
    pub scale: f32,
    pub primary: bool,
}

unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        list.push(Monitor {
            bounds: info.rcMonitor.into(),
            work: info.rcWork.into(),
            scale: dx.max(96) as f32 / 96.0,
            // MONITORINFOF_PRIMARY
            primary: info.dwFlags & 1 != 0,
        });
    }
    BOOL(1)
}

/// Every display, in the order Windows lists them.
pub fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(collect),
            LPARAM(&mut list as *mut Vec<Monitor> as isize),
        );
    }
    list
}

/// One entry of `popup_menu`: a label (greyed out when not enabled), or a separator.
pub enum PopupItem {
    Item(String, bool),
    Separator,
}

/// A Win32 popup menu at the pointer, owned by `owner`; the index of the chosen item. Modal:
/// call it after the click that opens it has been handled.
pub fn popup_menu(owner: HWND, items: &[PopupItem]) -> Option<usize> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, item) in items.iter().enumerate() {
            match item {
                PopupItem::Item(label, enabled) => {
                    let text = encode_wide(label);
                    let flags = if *enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
                    let _ = AppendMenuW(menu, flags, i + 1, pcwstr(&text));
                }
                PopupItem::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // The menu closes on a click elsewhere only while its owner is in front.
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            at.x,
            at.y,
            0,
            owner,
            None,
        );
        let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        (chosen.0 as usize).checked_sub(1)
    }
}
