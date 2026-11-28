//! The dock's own icon in the notification area: what Tarve's `app.tray({ tooltip, onClick, menu })`
//! gave the original. A click opens the gallery; a right-click opens the menu. The icon comes
//! back after Explorer restarts, or after the dock's tray host announces TaskbarCreated.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HBITMAP,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    GetCursorPos, HICON, HMENU, ICONINFO, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::native::wide::{encode_wide, pcwstr};

/// The app's icon (the original's `assets/icon.png`).
const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");
const CALLBACK: u32 = WM_APP + 0x51;
const UID: u32 = 1;
/// NOTIFYICON_VERSION_4 reports a left click as NIN_SELECT and the keyboard's Enter as NIN_KEYSELECT.
const NIN_SELECT: u32 = 0x400;
const NIN_KEYSELECT: u32 = 0x401;

/// One line of the icon's menu; None is a separator.
pub type TrayMenuItem = Option<(String, Rc<dyn Fn()>)>;

struct Tray {
    hwnd: HWND,
    icon: HICON,
    tooltip: String,
    on_click: Rc<dyn Fn()>,
    menu: Vec<TrayMenuItem>,
    taskbar_created: u32,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// The app's icon at the notification area's size.
fn app_icon() -> Option<HICON> {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.max(16) as u32;
    let px = crate::native::wic::decode_bytes(ICON_PNG, size)?;
    let (w, h) = (px.width as i32, px.height as i32);
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color: HBITMAP = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        // RGBA to the DIB's BGRA; icons take straight alpha.
        let out = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        for (o, i) in out.as_chunks_mut::<4>().0.iter_mut().zip(px.rgba.as_chunks::<4>().0) {
            *o = [i[2], i[1], i[0], i[3]];
        }
        let mask = CreateBitmap(w, h, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        let _ = DeleteObject(color);
        let _ = DeleteObject(mask);
        icon.ok()
    }
}

fn data(t: &Tray) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: t.hwnd,
        uID: UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: CALLBACK,
        hIcon: t.icon,
        ..Default::default()
    };
    let tip = encode_wide(&t.tooltip);
    let n = tip.len().min(d.szTip.len() - 1);
    d.szTip[..n].copy_from_slice(&tip[..n]);
    d.szTip[n] = 0;
    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    d
}

/// Adds the icon (or refreshes it when the notification area has it already).
fn announce() {
    TRAY.with(|t| {
        let Some(t) = t.borrow().as_ref().map(data) else { return };
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &t).as_bool() {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &t);
            }
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &t);
        }
    });
}

fn show_menu(hwnd: HWND) {
    let items: Vec<TrayMenuItem> = TRAY.with(|t| t.borrow().as_ref().map(|t| t.menu.clone()).unwrap_or_default());
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, item) in items.iter().enumerate() {
            match item {
                Some((label, _)) => {
                    let text = encode_wide(label);
                    let _ = AppendMenuW(menu, MF_STRING, i + 1, pcwstr(&text));
                }
                None => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // The menu closes on a click elsewhere only while its owner is in front.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            at.x,
            at.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let index = chosen.0 as usize;
        if index > 0
            && let Some(Some((_, action))) = items.get(index - 1)
        {
            crate::rt::guard("tray-icon", || action());
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == CALLBACK {
        // NOTIFYICON_VERSION_4: the event in the low word of lParam.
        match (lp.0 as u32) & 0xffff {
            NIN_SELECT | NIN_KEYSELECT => {
                let click = TRAY.with(|t| t.borrow().as_ref().map(|t| t.on_click.clone()));
                if let Some(f) = click {
                    crate::rt::guard("tray-icon", || f());
                }
            }
            WM_CONTEXTMENU => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    if TRAY.with(|t| t.borrow().as_ref().is_some_and(|t| t.taskbar_created == msg)) {
        announce();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Puts the dock's icon in the notification area (once; a second call changes nothing).
pub fn show_tray_icon(tooltip: &str, on_click: impl Fn() + 'static, menu: Vec<TrayMenuItem>) {
    if TRAY.with(|t| t.borrow().is_some()) {
        return;
    }
    let Some(icon) = app_icon() else {
        crate::log::write(format_args!("[tray-icon] no icon"));
        return;
    };
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: w!("WindowsBarRsTrayIcon"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // A top-level window, never shown: broadcasts (TaskbarCreated) don't reach message-only windows.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("WindowsBarRsTrayIcon"),
            w!("WindowsBar (Rust) tray icon"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        ) else {
            let _ = DestroyIcon(icon);
            crate::log::write(format_args!("[tray-icon] no window"));
            return;
        };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        TRAY.with(|t| {
            *t.borrow_mut() = Some(Tray {
                hwnd,
                icon,
                tooltip: tooltip.to_string(),
                on_click: Rc::new(on_click),
                menu,
                taskbar_created,
            })
        });
    }
    announce();
    // Explorer would keep a dead icon until the pointer passes over it.
    std::mem::forget(crate::services::exit::on_exit(remove_tray_icon));
}

/// Takes the icon out of the notification area.
pub fn remove_tray_icon() {
    let gone = TRAY.with(|t| t.borrow_mut().take());
    if let Some(t) = gone {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(&t));
            let _ = DestroyIcon(t.icon);
        }
    }
}
