//! Port of `src/native/win32.ts`: the Win32 helpers the dock uses. Everything here is
//! synchronous and cheap enough to poll.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::{BOOL, CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, keybd_event};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, APPBARDATA, IVirtualDesktopManager, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN, SHAppBarMessage, SHQueryUserNotificationState, VirtualDesktopManager,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetShellWindow, GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_TOPMOST, InternalGetWindowText, IsIconic,
    IsWindowVisible, IsZoomed, PostMessageW, SC_CLOSE, SC_MINIMIZE, SHOW_WINDOW_CMD, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETMOUSEHOVERTIME, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, SetWindowPos, ShowWindow, ShowWindowAsync,
    SwitchToThisWindow, SystemParametersInfoW, WINDOW_EX_STYLE, WM_CLOSE, WM_SYSCOMMAND, WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WindowFromPoint,
};
use windows::core::{GUID, PCWSTR, PWSTR, w};

use super::wide::{decode_wide, encode_wide, pcwstr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// `hwnd` as a map key (HWND is a pointer).
pub fn key(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

pub fn from_key(k: isize) -> HWND {
    HWND(k as *mut c_void)
}

fn own_pid() -> u32 {
    std::process::id()
}

/// The process of a window.
pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Explorer's taskbar window. FindWindow("Shell_TrayWnd") is not enough: the dock's own tray
/// host registers a window of that class on top, so it would be found first.
pub fn explorer_tray() -> Option<HWND> {
    let own = own_pid();
    let mut after = HWND::default();
    loop {
        let h = unsafe { FindWindowExW(HWND::default(), after, w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
        if h.is_invalid() {
            return None;
        }
        if window_pid(h) != own {
            return Some(h);
        }
        after = h;
    }
}

/// Physical bounds and work area of the monitor the window is on.
pub fn monitor_of(hwnd: HWND) -> (Rect, Rect) {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut info);
        (info.rcMonitor.into(), info.rcWork.into())
    }
}

/// The monitor under a point (physical screen px): its bounds, work area and scale.
pub fn monitor_at(x: i32, y: i32) -> (Rect, Rect, f32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut info);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(
            mon,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        );
        (info.rcMonitor.into(), info.rcWork.into(), dx.max(96) as f32 / 96.0)
    }
}

pub fn window_rect(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r.into()
}

/// Whether a key (VK_SHIFT, VK_CONTROL, …) was down when the input being handled was sent: the
/// Shift/Ctrl state of a click, as Tarve reports it with the press.
pub fn key_held(vk: u16) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk as i32) < 0 }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The top-level window under a physical screen point.
pub fn top_window_at(x: i32, y: i32) -> Option<HWND> {
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_invalid() {
            return None;
        }
        let root = GetAncestor(h, GA_ROOT);
        (!root.is_invalid()).then_some(root)
    }
}

pub fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

/// Colours on screen at the given physical points, as [r, g, b]; None where unreadable (off every
/// monitor). GetPixel asks DWM once per call (~4 ms each); each row of points is copied once.
pub fn screen_pixels(points: &[(i32, i32)]) -> Vec<Option<[u8; 3]>> {
    let mut out = vec![None; points.len()];
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let mut rows: HashMap<i32, Vec<usize>> = HashMap::new();
        for (i, &(x, y)) in points.iter().enumerate() {
            if x < vx || y < vy || x >= vx + vw || y >= vy + vh {
                continue;
            }
            rows.entry(y).or_default().push(i);
        }
        if rows.is_empty() {
            return out;
        }
        let screen = GetDC(HWND::default());
        if screen.is_invalid() {
            return out;
        }
        let mem = CreateCompatibleDC(screen);
        for (y, indexes) in rows {
            let xs: Vec<i32> = indexes.iter().map(|&i| points[i].0).collect();
            let left = *xs.iter().min().unwrap_or(&0);
            let width = xs.iter().max().unwrap_or(&0) - left + 1;
            let bitmap = CreateCompatibleBitmap(screen, width, 1);
            if bitmap.is_invalid() {
                continue;
            }
            let previous = SelectObject(mem, bitmap);
            let copied = BitBlt(mem, 0, 0, width, 1, screen, left, y, SRCCOPY).is_ok();
            SelectObject(mem, previous);
            if copied {
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -1,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bgra = vec![0u8; width as usize * 4];
                if GetDIBits(
                    mem,
                    bitmap,
                    0,
                    1,
                    Some(bgra.as_mut_ptr() as *mut c_void),
                    &mut info,
                    DIB_RGB_COLORS,
                ) != 0
                {
                    for (n, &i) in indexes.iter().enumerate() {
                        let o = (xs[n] - left) as usize * 4;
                        out[i] = Some([bgra[o + 2], bgra[o + 1], bgra[o]]);
                    }
                }
            }
            let _ = DeleteObject(bitmap);
        }
        let _ = DeleteDC(mem);
        ReleaseDC(HWND::default(), screen);
    }
    out
}

pub fn is_window_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// A top-level window titled `title` exists (any process).
pub fn window_exists(title: &str) -> bool {
    let title = encode_wide(title);
    unsafe { FindWindowExW(HWND::default(), HWND::default(), PCWSTR::null(), pcwstr(&title)) }
        .is_ok_and(|h| !h.is_invalid())
}

/// Whether a standard Win32 popup menu (class #32768, e.g. a tray icon's context menu) is on screen.
pub fn popup_menu_visible() -> bool {
    let mut after = HWND::default();
    loop {
        let Ok(h) = (unsafe { FindWindowExW(HWND::default(), after, w!("#32768"), PCWSTR::null()) }) else {
            return false;
        };
        if h.is_invalid() {
            return false;
        }
        if is_window_visible(h) {
            return true;
        }
        after = h;
    }
}

// ---------- Taskbar state (ABM_GETSTATE/ABM_SETSTATE; the dock's own AppBar comes with dock-window) ----------

/// Who SHAppBarMessage reaches: it finds the tray with FindWindow("Shell_TrayWnd"), which is the
/// dock's own tray host while that runs (tray-host). The host installs a route that hands the
/// call to Explorer directly.
pub type AppBarRoute = Box<dyn Fn(&mut dyn FnMut() -> usize) -> usize>;

thread_local! {
    static APP_BAR_ROUTE: RefCell<Option<AppBarRoute>> = const { RefCell::new(None) };
}

pub fn set_app_bar_route(route: Option<AppBarRoute>) {
    APP_BAR_ROUTE.with(|r| *r.borrow_mut() = route);
}

/// Runs an SHAppBarMessage call through the installed route (or directly).
pub fn route_app_bar(call: &mut dyn FnMut() -> usize) -> usize {
    APP_BAR_ROUTE.with(|r| match &*r.borrow() {
        Some(route) => route(call),
        None => call(),
    })
}

fn app_bar_message(message: u32, mut data: APPBARDATA) -> usize {
    route_app_bar(&mut || unsafe { SHAppBarMessage(message, &mut data) })
}

pub const ABS_AUTOHIDE: u32 = 1;
pub const ABS_ALWAYSONTOP: u32 = 2;

/// APPBARDATA with no window: the taskbar's own state, `lParam` the state to set.
fn app_bar_data(lparam: isize) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        lParam: LPARAM(lparam),
        ..Default::default()
    }
}

pub fn taskbar_state() -> u32 {
    app_bar_message(ABM_GETSTATE, app_bar_data(0)) as u32
}

pub fn set_taskbar_state(state: u32) {
    app_bar_message(ABM_SETSTATE, app_bar_data(state as isize));
}

thread_local! {
    static QUNS: Cell<(Option<Instant>, bool)> = const { Cell::new((None, false)) };
}

/// SHQueryUserNotificationState asks Explorer across processes (~7 ms a call): the answer is
/// reused for 1 s; the geometry check and ABN_FULLSCREENAPP still react at once.
fn shell_busy() -> bool {
    let (at, busy) = QUNS.with(Cell::get);
    if at.is_some_and(|t| t.elapsed().as_millis() < 1000) {
        return busy;
    }
    let busy = unsafe { SHQueryUserNotificationState() }
        .map(|s| s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE)
        .unwrap_or(false);
    QUNS.with(|q| q.set((Some(Instant::now()), busy)));
    busy
}

pub fn frame_bounds(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    Some(r.into())
}

/// True while a full-screen app, game, video or presentation owns the screen `dock` is on. The
/// shell's own answer misses many borderless full-screen windows (browsers on F11, players, most
/// games), so the window in front is checked as well: not maximized, frame covering the monitor.
pub fn fullscreen_app_active(dock: Option<HWND>) -> bool {
    if shell_busy() {
        return true;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        // A maximized window with a title bar fills the work area, not the screen.
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        if IsZoomed(fg).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        if window_pid(fg) == own_pid() {
            return false;
        }
        let cls = window_class(fg);
        if cls == "Progman" || cls == "WorkerW" || cls == "Shell_TrayWnd" {
            return false;
        }
        let frame = frame_bounds(fg).unwrap_or_else(|| window_rect(fg));
        let (monitor, _) = monitor_of(dock.unwrap_or(fg));
        let (own, _) = monitor_of(fg);
        if own.left != monitor.left || own.top != monitor.top {
            return false; // another screen
        }
        frame.left <= monitor.left
            && frame.top <= monitor.top
            && frame.right >= monitor.right
            && frame.bottom >= monitor.bottom
    }
}

pub const SW_HIDE: i32 = 0;
pub const SW_SHOWNA: i32 = 8;
pub const SW_RESTORE: i32 = 9;
pub const SW_MINIMIZE: i32 = 6;

pub fn show_window(hwnd: HWND, cmd: i32) {
    unsafe {
        let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(cmd));
    }
}

/// Whether a mouse button (left, right or middle) is held down now.
pub fn mouse_button_down() -> bool {
    [0x01, 0x02, 0x04]
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
}

/// Puts a topmost window above the other topmost ones, without activating, moving or sizing it.
pub fn raise_topmost(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE);
    }
}

/// ShowWindow for another process's window without waiting for its thread (it may be busy).
pub fn show_window_async(hwnd: HWND, cmd: i32) {
    unsafe {
        let _ = ShowWindowAsync(hwnd, SHOW_WINDOW_CMD(cmd));
    }
}

// ---------- Top-level windows ----------

#[derive(Clone, Debug, PartialEq)]
pub struct TopWindow {
    pub hwnd: isize,
    pub title: String,
    pub pid: u32,
    pub exe: String,
    pub minimized: bool,
}

thread_local! {
    static EXE_CACHE: RefCell<HashMap<u32, String>> = RefCell::new(HashMap::new());
    static OWN_TASKBAR_TITLES: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

pub fn exe_path_of(pid: u32) -> String {
    if let Some(p) = EXE_CACHE.with(|c| c.borrow().get(&pid).cloned()) {
        return p;
    }
    let mut path = String::new();
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 1024];
            let mut size = buf.len() as u32;
            if QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                path = String::from_utf16_lossy(&buf[..size as usize]);
            }
            let _ = CloseHandle(handle);
        }
    }
    EXE_CACHE.with(|c| c.borrow_mut().insert(pid, path.clone()));
    path
}

/// A window's title. For this process's windows GetWindowText would send WM_GETTEXT to the UI
/// thread (busy while painting): InternalGetWindowText reads the kept text for those.
fn window_title(hwnd: HWND, own: bool) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe {
        if own {
            InternalGetWindowText(hwnd, &mut buf)
        } else {
            GetWindowTextW(hwnd, &mut buf)
        }
    };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

/// Titles of this app's windows that appear on the taskbar like any app's (the settings window).
pub fn show_own_window_on_taskbar(title: &str) {
    OWN_TASKBAR_TITLES.with(|t| t.borrow_mut().insert(title.to_string()));
}

struct Collect {
    all_desktops: bool,
    out: Vec<TopWindow>,
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
    let c = unsafe { &mut *(lp.0 as *mut Collect) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let pid = window_pid(hwnd);
        let own = pid == own_pid();
        // GetWindowTextLength would message the dock's own windows (see window_title).
        if !own && GetWindowTextLengthW(hwnd) == 0 {
            return BOOL(1);
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if ex.contains(WS_EX_TOOLWINDOW) && !ex.contains(WS_EX_APPWINDOW) {
            return BOOL(1);
        }
        if owned && !ex.contains(WS_EX_APPWINDOW) {
            return BOOL(1);
        }
        let cloaked = is_cloaked(hwnd);
        if cloaked && !c.all_desktops {
            return BOOL(1);
        }
        let title = window_title(hwnd, own);
        if title.is_empty() {
            return BOOL(1);
        }
        // Virtual desktops, as the taskbar filters them (VirtualDesktopTaskbarFilter).
        if if cloaked {
            !on_other_desktop(hwnd)
        } else {
            !c.all_desktops && on_other_desktop(hwnd)
        } {
            return BOOL(1);
        }
        // Of this app's own windows only the registered ones belong on the taskbar.
        if own && !OWN_TASKBAR_TITLES.with(|t| t.borrow().contains(&title)) {
            return BOOL(1);
        }
        c.out.push(TopWindow {
            hwnd: key(hwnd),
            title,
            pid,
            exe: exe_path_of(pid),
            minimized: IsIconic(hwnd).as_bool(),
        });
    }
    BOOL(1)
}

/// Windows that belong on a taskbar: visible, unowned, not tool windows, not cloaked.
pub fn list_taskbar_windows(all_desktops: bool) -> Vec<TopWindow> {
    let mut c = Collect {
        all_desktops,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut c as *mut Collect as isize));
    }
    EXE_CACHE.with(|e| {
        if e.borrow().len() > 512 {
            e.borrow_mut().clear();
        }
    });
    c.out
}

/// Hidden by DWM (another virtual desktop, a Store app suspended): not on the taskbar then.
pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4);
    }
    cloaked != 0
}

thread_local! {
    /// None = not created yet; Some(None) = unavailable.
    static VDM: RefCell<Option<Option<IVirtualDesktopManager>>> = const { RefCell::new(None) };
}

/// Drops the COM objects kept here, before the process exits.
pub fn release() {
    VDM.with(|v| v.borrow_mut().take());
}

fn desktop_manager() -> Option<IVirtualDesktopManager> {
    VDM.with(|v| {
        v.borrow_mut()
            .get_or_insert_with(|| unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() })
            .clone()
    })
}

/// Whether the window sits on a virtual desktop other than the one shown, as the taskbar tells
/// (IsWindowOnCurrentVirtualDesktop). A window no desktop tracks (GetWindowDesktopId fails or
/// gives GUID_NULL) is not on another desktop.
pub fn on_other_desktop(hwnd: HWND) -> bool {
    let Some(m) = desktop_manager() else { return false };
    unsafe {
        match m.IsWindowOnCurrentVirtualDesktop(hwnd) {
            Ok(current) if !current.as_bool() => {}
            _ => return false,
        }
        match m.GetWindowDesktopId(hwnd) {
            Ok(id) => id != GUID::zeroed(),
            Err(_) => false,
        }
    }
}

/// Whether the window is left off the taskbar for being cloaked. Windows on another virtual
/// desktop are cloaked by the shell; with "all desktops" the taskbar lists them anyway.
pub fn cloaked_off(hwnd: HWND, all_desktops: bool) -> bool {
    if !is_cloaked(hwnd) {
        return !all_desktops && on_other_desktop(hwnd);
    }
    !(all_desktops && on_other_desktop(hwnd))
}

pub fn is_minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn foreground_window() -> Option<HWND> {
    let h = unsafe { GetForegroundWindow() };
    (!h.is_invalid()).then_some(h)
}

/// As the taskbar does it: no synthetic keys. The click on the dock makes this process the one
/// that received the last input, so Windows lets it hand the foreground over.
pub fn activate_window(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(SW_RESTORE));
        }
        // Elevated apps refuse ShowWindow from this process; SwitchToThisWindow goes through the shell.
        if IsIconic(hwnd).as_bool() || !SetForegroundWindow(hwnd).as_bool() {
            SwitchToThisWindow(hwnd, true);
        }
    }
}

/// Brings a window of this process to the front when no input of its own allows that (a key
/// a hook caught went to another app): joins the foreground window's input queue for the switch,
/// as AutoHotkey's WinActivate does. True when the window is in front.
pub fn take_foreground(hwnd: HWND) -> bool {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::BringWindowToTop;
    unsafe {
        let front = GetForegroundWindow();
        if front == hwnd {
            return true;
        }
        let theirs = GetWindowThreadProcessId(front, None);
        let ours = GetCurrentThreadId();
        let joined = theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if joined {
            let _ = AttachThreadInput(ours, theirs, false);
        }
        GetForegroundWindow() == hwnd
    }
}

/// How long the pointer must rest for a hover to count (SPI_GETMOUSEHOVERTIME, 400 ms by default).
pub fn mouse_hover_time() -> u32 {
    let mut ms = 0u32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEHOVERTIME,
            0,
            Some(&mut ms as *mut u32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() { ms } else { 400 }
}

/// The desktop takes the foreground (nothing left to activate).
pub fn activate_desktop() {
    unsafe {
        let desktop = GetShellWindow();
        if !desktop.is_invalid() {
            let _ = SetForegroundWindow(desktop);
        }
    }
}

/// The window that owns `hwnd` (a dialog's main window), or None.
pub fn owner_of(hwnd: HWND) -> Option<HWND> {
    unsafe { GetWindow(hwnd, GW_OWNER) }.ok().filter(|h| !h.is_invalid())
}

/// The system menu's Minimize, as the taskbar sends it (works for elevated apps too).
pub fn minimize_window(hwnd: HWND) {
    unsafe {
        if PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0)).is_err() {
            let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(SW_MINIMIZE));
        }
    }
}

/// The system menu's Close (SC_CLOSE), as the taskbar's "Close window".
pub fn close_window(hwnd: HWND) {
    unsafe {
        if PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)).is_err() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------- App identity (Store apps share one host exe) ----------

fn core_window(frame: HWND) -> Option<HWND> {
    unsafe { FindWindowExW(frame, HWND::default(), w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) }
        .ok()
        .filter(|h| !h.is_invalid())
}

fn app_user_model_id(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = GetApplicationUserModelId(handle, &mut len, PWSTR(buf.as_mut_ptr())).is_ok();
        let _ = CloseHandle(handle);
        if ok {
            decode_wide(&buf[..(len as usize).saturating_sub(1).min(buf.len())])
        } else {
            String::new()
        }
    }
}

/// The AppUserModelID of a Store app window (shown as ApplicationFrameHost.exe): its CoreWindow's
/// process knows it. Opens the app again and finds its icon through shell:AppsFolder\<id>.
pub fn store_app_id(frame: HWND) -> String {
    match core_window(frame) {
        Some(core) => app_user_model_id(window_pid(core)),
        None => String::new(),
    }
}

/// The process that owns what a window shows: a Store frame's app, else the window's own.
pub fn app_process_of(hwnd: HWND) -> u32 {
    window_pid(core_window(hwnd).unwrap_or(hwnd))
}

/// Ends a process at once, as the taskbar's "End task". False when Windows refuses.
pub fn terminate_process(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

/// The AppUserModelID of a packaged process (MSIX desktop apps), or "" for a plain Win32 one.
pub fn packaged_app_id(pid: u32) -> String {
    app_user_model_id(pid)
}

/// The visible part of a window inside its window rect (Windows 10/11 frames carry invisible
/// resize borders a thumbnail would show as margins). None for a minimized window.
pub fn visible_frame(hwnd: HWND) -> Option<Rect> {
    if is_minimized(hwnd) {
        return None;
    }
    let outer = window_rect(hwnd);
    let r = frame_bounds(hwnd)?;
    let frame = Rect {
        left: r.left - outer.left,
        top: r.top - outer.top,
        right: r.right - outer.left,
        bottom: r.bottom - outer.top,
    };
    (frame.right > frame.left && frame.bottom > frame.top).then_some(frame)
}

/// A rectangle of the window's client area (SetThumbnailClip's coordinates) inside its window
/// rect, as a DWM thumbnail's source takes it. None for a minimized window.
pub fn client_rect_in_window(hwnd: HWND, rect: Rect) -> Option<Rect> {
    if is_minimized(hwnd) {
        return None;
    }
    let outer = window_rect(hwnd);
    let mut p = POINT::default();
    if !unsafe { ClientToScreen(hwnd, &mut p) }.as_bool() {
        return None;
    }
    let (dx, dy) = (p.x - outer.left, p.y - outer.top);
    Some(Rect {
        left: rect.left + dx,
        top: rect.top + dy,
        right: rect.right + dx,
        bottom: rect.bottom + dy,
    })
}

// ---------- Keyboard ----------

pub mod vk {
    pub const LWIN: u8 = 0x5b;
    pub const MEDIA_NEXT: u8 = 0xb0;
    pub const MEDIA_PREV: u8 = 0xb1;
    pub const MEDIA_PLAY_PAUSE: u8 = 0xb3;
    pub const VOLUME_MUTE: u8 = 0xad;
}

/// Presses keys together, like a shortcut (Win+N): down in order, up in reverse.
pub fn tap_keys(vks: &[u8]) {
    unsafe {
        for &v in vks {
            keybd_event(v, 0, KEYBD_EVENT_FLAGS(0), 0);
        }
        for &v in vks.iter().rev() {
            keybd_event(v, 0, KEYEVENTF_KEYUP, 0);
        }
    }
}

pub fn tap_key(v: u8) {
    tap_keys(&[v]);
}

// ---------- System metrics ----------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Memory {
    /// 0–100.
    pub load: u32,
    pub total: u64,
    pub used: u64,
}

pub fn memory_status() -> Memory {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GlobalMemoryStatusEx(&mut m) };
    Memory {
        load: m.dwMemoryLoad,
        total: m.ullTotalPhys,
        used: m.ullTotalPhys - m.ullAvailPhys,
    }
}

thread_local! {
    static LAST_TIMES: Cell<Option<(u64, u64, u64)>> = const { Cell::new(None) };
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// CPU usage 0..100 since the previous call.
pub fn cpu_usage() -> f64 {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    let _ = unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) };
    let now = (ft(idle), ft(kernel), ft(user));
    let Some(prev) = LAST_TIMES.with(|l| l.replace(Some(now))) else {
        return 0.0;
    };
    let idle = now.0.wrapping_sub(prev.0) as f64;
    let total = (now.1.wrapping_sub(prev.1) + now.2.wrapping_sub(prev.2)) as f64;
    if total > 0.0 {
        ((1.0 - idle / total) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Power {
    pub has_battery: bool,
    pub percent: u8,
    pub charging: bool,
}

pub fn power_status() -> Power {
    let mut s = SYSTEM_POWER_STATUS::default();
    let _ = unsafe { GetSystemPowerStatus(&mut s) };
    let (flag, percent) = (s.BatteryFlag, s.BatteryLifePercent);
    Power {
        has_battery: flag != 128 && flag != 255 && percent != 255,
        percent,
        charging: s.ACLineStatus == 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_readings_are_sane() {
        let m = memory_status();
        assert!(m.total > 0 && m.used <= m.total && m.load <= 100);
        cpu_usage();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let cpu = cpu_usage();
        assert!((0.0..=100.0).contains(&cpu));
    }

    #[test]
    fn lists_some_taskbar_windows_without_crashing() {
        let list = list_taskbar_windows(false);
        assert!(list.iter().all(|w| !w.title.is_empty()));
    }
}
