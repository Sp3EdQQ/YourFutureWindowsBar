//! Port of `src/native/desktop.ts`: shell surfaces opened the way the taskbar opens them, through
//! Explorer or a shell URI, never with synthetic shortcuts (a faked Win+N or ALT counts as
//! keyboard use, and Windows then draws focus rectangles on what it focuses).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::{EWX_LOGOFF, ExitWindowsEx, LockWorkStation, SHUTDOWN_REASON};
use windows::Win32::UI::Shell::{
    ILFree, IShellDispatch4, SHOpenFolderAndSelectItems, SHParseDisplayName, Shell, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, FindWindowW, PostMessageW, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SW_SHOWNORMAL,
    SendMessageTimeoutW, SetForegroundWindow, WM_COMMAND, WM_SYSCOMMAND,
};
use windows::core::{HSTRING, PCWSTR};

use super::shell_events::{Follow, ShellEvent, follow_foreground, on_shell_event};
use super::win32::{
    exe_path_of, explorer_tray, foreground_window, from_key, tap_key, tap_keys, vk, window_class, window_pid,
};
use crate::rt;

/// Opens a URI, program or shortcut through the shell, in-process (no cmd.exe, no quoting).
pub fn open_uri(uri: &str, directory: Option<&str>, verb: &str) -> bool {
    open_with_args(uri, "", directory, verb)
}

/// `open_uri` with a command line for the program (ShellExecute's parameters; "" for none).
pub fn open_with_args(uri: &str, args: &str, directory: Option<&str>, verb: &str) -> bool {
    let (uri_w, verb_w, args_w) = (HSTRING::from(uri), HSTRING::from(verb), HSTRING::from(args));
    let params = if args.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(args_w.as_ptr())
    };
    let dir_w = directory.map(HSTRING::from);
    let dir = dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    let r = unsafe { ShellExecuteW(HWND::default(), &verb_w, &uri_w, params, dir, SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        elog!("[desktop] ShellExecuteW failed {uri}");
        return false;
    }
    true
}

/// Fallback through IShellDispatch4::ToggleDesktop.
fn toggle_desktop_com() -> bool {
    unsafe {
        let Ok(shell) =
            CoCreateInstance::<_, IShellDispatch4>(&Shell, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER)
        else {
            return false;
        };
        shell.ToggleDesktop().is_ok()
    }
}

/// Sends a command to Explorer's taskbar window; success is delivery.
fn tray_command(id: usize) -> bool {
    let Some(tray) = explorer_tray() else { return false };
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            tray,
            WM_COMMAND,
            WPARAM(id),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            500,
            Some(&mut result),
        )
        .0 != 0
    }
}

/// Toggles the Explorer desktop without synthetic keyboard input (WM_COMMAND 407 to the taskbar).
pub fn toggle_desktop() -> bool {
    tray_command(407) || toggle_desktop_com()
}

thread_local! {
    static DRAG_PEEK: Cell<Option<crate::rt::TimerId>> = const { Cell::new(None) };
}

/// Whether the desktop itself is in front (after "show desktop", or a click on it).
fn desktop_in_front() -> bool {
    crate::native::win32::foreground_window()
        .is_some_and(|h| matches!(crate::native::win32::window_class(h).as_str(), "Progman" | "WorkerW"))
}

/// Files dragged onto the dock's "show desktop" strip: once they rest there for the system hover
/// time the desktop shows (not toggled back when it already does), so they can be dropped on it.
pub fn show_desktop_on_drag(hovered: bool) {
    DRAG_PEEK.with(crate::rt::clear_slot);
    if !hovered {
        return;
    }
    let t = crate::rt::set_timeout(crate::native::win32::mouse_hover_time() as u64, || {
        DRAG_PEEK.with(|d| d.set(None));
        if !desktop_in_front() {
            toggle_desktop();
        }
    });
    DRAG_PEEK.with(|d| d.set(Some(t)));
}

/// The Start button: SC_TASKLIST to Explorer's taskbar opens the Start menu, or closes it when open.
pub fn open_start_menu() {
    let posted =
        explorer_tray().is_some_and(|t| unsafe { PostMessageW(t, WM_SYSCOMMAND, WPARAM(0xf130), LPARAM(0)).is_ok() });
    if !posted {
        tap_key(vk::LWIN);
    }
}

/// The Run dialog (Explorer's own File > Run command).
pub fn open_run_dialog() {
    if !tray_command(401) {
        tap_keys(&[vk::LWIN, 0x52]);
    }
}

thread_local! {
    static HOSTS: RefCell<HashMap<u32, bool>> = RefCell::new(HashMap::new());
    static FLYOUT: RefCell<Option<Rc<Follow>>> = const { RefCell::new(None) };
    static LAST_FLYOUT_CLASS: RefCell<String> = const { RefCell::new(String::new()) };
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

/// Processes that draw the taskbar's flyouts.
fn is_flyout(hwnd: Option<HWND>) -> bool {
    let Some(hwnd) = hwnd else { return false };
    let pid = window_pid(hwnd);
    if let Some(h) = HOSTS.with(|h| h.borrow().get(&pid).copied()) {
        return h;
    }
    let exe = exe_path_of(pid).to_ascii_lowercase();
    let host = exe.ends_with("\\shellhost.exe") || exe.ends_with("\\shellexperiencehost.exe");
    HOSTS.with(|h| {
        let mut h = h.borrow_mut();
        if h.len() > 64 {
            h.clear();
        }
        h.insert(pid, host);
    });
    host
}

const QUICK_SETTINGS: &str = "ControlCenterWindow";

/// Whether a flyout is, or just was, the active window (clicking the dock closes it first).
fn flyout() -> Rc<Follow> {
    if !LISTENING.with(|l| l.replace(true)) {
        // The window class of the flyout last in front: Quick Settings or the notification center.
        std::mem::forget(on_shell_event(|e| {
            if let ShellEvent::Foreground { hwnd } = e
                && *hwnd != 0
                && is_flyout(Some(from_key(*hwnd)))
            {
                LAST_FLYOUT_CLASS.with(|c| *c.borrow_mut() = window_class(from_key(*hwnd)));
            }
        }));
    }
    FLYOUT.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| {
                follow_foreground(
                    |h| is_flyout(Some(from_key(h))),
                    foreground_window().map(super::win32::key),
                    None,
                )
            })
            .clone()
    })
}

/// The taskbar's flyouts close when they lose activation and the taskbar button toggles them; the
/// dock does not take activation, so it hands its foreground rights to the shell first.
fn toggle_flyout(uri: &str, window_class_name: Option<&str>, keys: &[u8]) {
    let follow = flyout();
    let front = foreground_window();
    let open = is_flyout(front) || follow.recently(400);
    let flyout_class = if is_flyout(front) {
        front.map(window_class).unwrap_or_default()
    } else {
        LAST_FLYOUT_CLASS.with(|c| c.borrow().clone())
    };
    let same = match window_class_name {
        Some(c) => flyout_class == c,
        None => flyout_class != QUICK_SETTINGS,
    };
    if open && same {
        follow.reset();
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if !open_uri(uri, None, "open") {
        tap_keys(keys);
        return;
    }
    // Activate it if the shell left it inactive; an inactive flyout never closes on an outside click.
    let Some(class) = window_class_name.map(str::to_string) else {
        return;
    };
    rt::set_timeout(250, move || {
        if is_flyout(foreground_window()) {
            return;
        }
        let name = HSTRING::from(class.as_str());
        unsafe {
            if let Ok(w) = FindWindowW(&name, PCWSTR::null())
                && !w.is_invalid()
            {
                let _ = SetForegroundWindow(w);
            }
        }
    });
}

/// Notification center with the calendar, as clicking the taskbar clock opens and closes it.
pub fn open_notification_center() {
    toggle_flyout("ms-actioncenter:", None, &[vk::LWIN, 0x4e]);
}

/// Quick settings (network, volume, battery), as clicking those taskbar icons does.
pub fn open_quick_settings() {
    toggle_flyout(
        "ms-actioncenter:controlcenter/&showFooter=true",
        Some(QUICK_SETTINGS),
        &[vk::LWIN, 0x41],
    );
}

/// "Otwórz lokalizację pliku": Explorer opens the folder with the item selected.
pub fn show_in_folder(path: &str) -> bool {
    let wide = HSTRING::from(path);
    let mut pidl = std::ptr::null_mut();
    unsafe {
        if SHParseDisplayName(&wide, None, &mut pidl, 0, None).is_err() || pidl.is_null() {
            return false;
        }
        let ok = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
        ILFree(Some(pidl));
        ok
    }
}

/// "Wyloguj się" in Start's power menu: ends the session.
pub fn sign_out() {
    unsafe {
        let _ = ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0));
    }
}

/// "Zablokuj": the lock screen, as Win+L.
pub fn lock() {
    unsafe {
        let _ = LockWorkStation();
    }
}

/// "Uśpij": sleep, never hibernate, as Start does.
pub fn sleep() {
    unsafe {
        let _ = SetSuspendState(false, false, false);
    }
}
