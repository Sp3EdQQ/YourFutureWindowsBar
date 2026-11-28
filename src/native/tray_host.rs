//! Port of `src/native/tray-host.ts`: hosts the notification area the way RetroBar/ManagedShell do.
//! Shell_NotifyIcon and SHAppBarMessage find the tray with FindWindow("Shell_TrayWnd"), which
//! returns the topmost window of that class: this module creates one above Explorer's, reads every
//! NOTIFYICONDATA it receives (WM_COPYDATA) and forwards every message to Explorer's tray, so
//! Explorer keeps working as before. A "TaskbarCreated" broadcast makes running apps re-add their
//! icons here.
//!
//! The windows live on a thread of their own that sleeps in GetMessage as Explorer's tray thread
//! does: senders get Explorer's answer at once and the UI thread is only told what arrived.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Shell::{SHLockShared, SHUnlockShared};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::shell_icon::{Rgba, icon_pixels};
use super::win32::{Rect, set_app_bar_route, window_pid};
use crate::rt::{self, TimerId};

const WM_COPYDATA_MSG: u32 = 0x004a;
const WM_USER_MSG: u32 = 0x0400;
/// Asks the host thread to take its windows down.
const WM_HOST_QUIT: u32 = WM_APP + 40;
const KEEP_FIRST_TIMER: usize = 1;

// ---------------------------------------------------------------- messages the host passes out

/// One NOTIFYICONDATA as it arrived: message 0 add, 1 modify, 2 delete, 3 set focus, 4 set version.
#[derive(Clone, Debug, Default)]
pub struct NotifyIconMessage {
    pub message: u32,
    pub hwnd: isize,
    pub uid: u32,
    pub flags: u32,
    pub callback: u32,
    /// The icon's pixels (NIF_ICON), read before the sender got its answer.
    pub icon: Option<Rgba>,
    pub tip: String,
    pub state: u32,
    pub state_mask: u32,
    pub version: u32,
    pub guid: String,
}

/// One THUMBBUTTON as the app passed it (THB_* in `mask` says which fields count).
#[derive(Clone, Debug, Default)]
pub struct ThumbButtonData {
    pub mask: u32,
    pub id: u32,
    /// Index into the window's image list (THB_BITMAP).
    pub bitmap: u32,
    /// The pixels of hIcon (THB_ICON), read before the app got its answer.
    pub icon: Option<Rgba>,
    pub tip: String,
    /// THBF_*: 1 disabled, 2 dismiss on click, 4 no background, 8 hidden, 0x10 non-interactive.
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub enum ThumbBarCall {
    Add(Vec<ThumbButtonData>),
    Update(Vec<ThumbButtonData>),
    Images(Vec<Option<Rgba>>),
    Tooltip(Option<String>),
    Clip(Option<Rect>),
}

/// An ITaskbarList call that reached the task band (WM_USER range), with its raw arguments.
#[derive(Clone, Debug)]
pub struct TaskbandMessage {
    pub msg: u32,
    pub wparam: usize,
    pub lparam: isize,
    /// SetOverlayIcon's badge pixels.
    pub icon: Option<Rgba>,
    /// A thumbnail toolbar, tooltip or clip call, read from its shared memory while the app waited.
    pub thumb_bar: Option<ThumbBarCall>,
}

pub enum HostEvent {
    NotifyIcon(NotifyIconMessage),
    Taskband(TaskbandMessage),
}

/// The UI thread's receiver of what the host saw.
type Handler = Rc<dyn Fn(HostEvent)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
    static REANNOUNCE: Cell<Option<TimerId>> = const { Cell::new(None) };
}

/// The host thread and its tray window, while hosting.
static HOST: Mutex<Option<(u32, isize)>> = Mutex::new(None);
/// Our Shell_TrayWnd (0 while not hosting): the host thread's keep-first check reads it.
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// The dock's own AppBar call is going on: our tray stays out of FindWindow's way meanwhile.
static ROUTING: AtomicBool = AtomicBool::new(false);
static DEBUG: AtomicBool = AtomicBool::new(false);

fn emit(event: HostEvent) {
    rt::post(move || {
        if let Some(h) = HANDLER.with(|h| h.borrow().clone()) {
            h(event);
        }
    });
}

// ---------------------------------------------------------------- parsing

fn read_wide(bytes: &[u8], offset: usize, chars: usize) -> String {
    let end = (offset + chars * 2).min(bytes.len());
    if offset >= end {
        return String::new();
    }
    let units: Vec<u16> = bytes[offset..end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..len])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn i32_at(b: &[u8], o: usize) -> i32 {
    u32_at(b, o) as i32
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn guid_string(b: &[u8]) -> String {
    let tail: String = b[8..16].iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        u32_at(b, 0),
        u16_at(b, 4),
        u16_at(b, 6),
        &tail[..4],
        &tail[4..]
    )
}

/// SHELLTRAYDATA: signature 0x34753423, message, then a NOTIFYICONDATA with 32-bit handles.
pub fn parse_tray_data(bytes: &[u8]) -> Option<NotifyIconMessage> {
    let size = bytes.len();
    if size < 8 + 24 || u32_at(bytes, 0) != 0x3475_3423 {
        return None;
    }
    let n = 8;
    let has = |o: usize, len: usize| n + o + len <= size;
    let guid = has(936, 16).then(|| &bytes[n + 936..n + 952]);
    Some(NotifyIconMessage {
        message: u32_at(bytes, 4),
        hwnd: u32_at(bytes, n + 4) as isize,
        uid: u32_at(bytes, n + 8),
        flags: u32_at(bytes, n + 12),
        callback: u32_at(bytes, n + 16),
        icon: None,
        tip: if has(24, 256) {
            read_wide(bytes, n + 24, 128)
        } else {
            String::new()
        },
        state: if has(280, 4) { u32_at(bytes, n + 280) } else { 0 },
        state_mask: if has(284, 4) { u32_at(bytes, n + 284) } else { 0 },
        version: if has(800, 4) { u32_at(bytes, n + 800) } else { 0 },
        guid: guid
            .filter(|g| g.iter().any(|&x| x != 0))
            .map(guid_string)
            .unwrap_or_default(),
    })
}

// Seen on Windows 11: these reach the task band with wParam the window and lParam an SHAllocShared
// block made for the band's process (ours), which the app frees as soon as it has its answer; a 0
// answer fails the call (ERROR_TIMEOUT). So they are not forwarded (Explorer could not open the
// block) and are answered here, after the block is read.
pub const TBL_THUMBBAR_ADD: u32 = 0x44c;
pub const TBL_THUMBBAR_UPDATE: u32 = 0x44d;
pub const TBL_THUMBBAR_IMAGELIST: u32 = 0x44e;
pub const TBL_SET_OVERLAY_ICON: u32 = 0x44f;
pub const TBL_THUMBNAIL_TOOLTIP: u32 = 0x450;
pub const TBL_THUMBNAIL_CLIP: u32 = 0x451;
const THUMBBAR_MESSAGES: [u32; 5] = [
    TBL_THUMBBAR_ADD,
    TBL_THUMBBAR_UPDATE,
    TBL_THUMBBAR_IMAGELIST,
    TBL_THUMBNAIL_TOOLTIP,
    TBL_THUMBNAIL_CLIP,
];

/// The bytes of a shared-memory block handed to our process (up to the end of its mapping).
fn read_shared(handle: usize) -> Option<Vec<u8>> {
    unsafe {
        let view = SHLockShared(HANDLE(handle as *mut c_void), GetCurrentProcessId());
        if view.is_null() {
            return None;
        }
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let got = VirtualQuery(Some(view), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>());
        let out = (got != 0)
            .then(|| {
                let size = mbi.RegionSize as isize - (view as isize - mbi.BaseAddress as isize);
                (size > 0).then(|| std::slice::from_raw_parts(view as *const u8, (size as usize).min(1 << 20)).to_vec())
            })
            .flatten();
        let _ = SHUnlockShared(view);
        out
    }
}

/// THUMBBUTTON with a 32-bit hIcon: mask, id, bitmap, hIcon, szTip[260], flags.
const THUMBBUTTON_SIZE: usize = 4 * 4 + 520 + 4;

fn hicon(v: u32) -> HICON {
    HICON(v as i32 as isize as *mut c_void)
}

fn parse_buttons(bytes: &[u8]) -> Vec<ThumbButtonData> {
    let count = u32_at(bytes, 0).min(7) as usize;
    let mut buttons = Vec::new();
    for i in 0..count {
        let o = 4 + i * THUMBBUTTON_SIZE;
        if o + THUMBBUTTON_SIZE > bytes.len() {
            break;
        }
        let mask = u32_at(bytes, o);
        let h = u32_at(bytes, o + 12);
        buttons.push(ThumbButtonData {
            mask,
            id: u32_at(bytes, o + 4),
            bitmap: u32_at(bytes, o + 8),
            icon: if mask & 0x2 != 0 && h != 0 {
                icon_pixels(hicon(h))
            } else {
                None
            },
            tip: read_wide(bytes, o + 16, 260),
            flags: u32_at(bytes, o + 536),
        });
    }
    buttons
}

/// A BMP as ImageList_Write stores it: file header, BITMAPINFOHEADER, palette, rows.
struct Bmp {
    width: usize,
    height: usize,
    bpp: usize,
    bits: usize,
    stride: usize,
    bottom_up: bool,
    end: usize,
}

impl Bmp {
    fn row(&self, y: usize) -> usize {
        self.bits + self.stride * if self.bottom_up { self.height - 1 - y } else { y }
    }
}

fn read_bmp(b: &[u8], at: usize) -> Option<Bmp> {
    if at + 54 > b.len() || u16_at(b, at) != 0x4d42 {
        return None;
    }
    let bits = at + u32_at(b, at + 10) as usize;
    let width = i32_at(b, at + 18);
    let height = i32_at(b, at + 22);
    let bpp = u16_at(b, at + 28) as usize;
    let stride = ((width as usize * bpp).div_ceil(32)) * 4;
    let rows = height.unsigned_abs() as usize;
    if width <= 0 || bits + stride * rows > b.len() {
        return None;
    }
    Some(Bmp {
        width: width as usize,
        height: rows,
        bpp,
        bits,
        stride,
        bottom_up: height > 0,
        end: bits + stride * rows,
    })
}

/// ThumbBarSetImageList's image list, as the block carries it: its size, then ImageList_Write's
/// stream (ILHEAD, the images' bitmap, the mask's when ILC_MASK). Images sit cx×cy in a grid.
fn image_list_pixels(b: &[u8]) -> Vec<Option<Rgba>> {
    let h = 4;
    if b.len() < h + 28 || u16_at(b, h) != 0x4c49 {
        return Vec::new();
    }
    let count = u16_at(b, h + 4) as usize;
    let cx = u16_at(b, h + 10) as usize;
    let cy = u16_at(b, h + 12) as usize;
    let flags = u16_at(b, h + 18);
    let Some(color) = read_bmp(b, h + 28) else {
        return Vec::new();
    };
    if cx == 0 || cy == 0 || (color.bpp != 32 && color.bpp != 24) {
        return Vec::new();
    }
    let mask = if flags & 0x1 != 0 { read_bmp(b, color.end) } else { None };
    let columns = (color.width / cx).max(1);
    let mut images = Vec::new();
    for i in 0..count {
        let left = (i % columns) * cx;
        let top = (i / columns) * cy;
        if top + cy > color.height {
            images.push(None);
            continue;
        }
        let mut rgba = vec![0u8; cx * cy * 4];
        let mut any_alpha = false;
        for y in 0..cy {
            let src = color.row(top + y);
            for x in 0..cx {
                let s = src + (left + x) * (color.bpp / 8);
                let o = (y * cx + x) * 4;
                rgba[o] = b[s + 2];
                rgba[o + 1] = b[s + 1];
                rgba[o + 2] = b[s];
                rgba[o + 3] = if color.bpp == 32 { b[s + 3] } else { 0 };
                any_alpha |= rgba[o + 3] != 0;
            }
        }
        if !any_alpha {
            for y in 0..cy {
                for x in 0..cx {
                    let bit = match &mask {
                        Some(m) if m.bpp == 1 => (b[m.row(top + y) + ((left + x) >> 3)] >> (7 - ((left + x) & 7))) & 1,
                        _ => 0,
                    };
                    rgba[(y * cx + x) * 4 + 3] = if bit != 0 { 0 } else { 255 };
                }
            }
        }
        images.push(Some(Rgba {
            width: cx as u32,
            height: cy as u32,
            rgba,
        }));
    }
    images
}

/// Reads a thumbnail-toolbar call while its sender still waits.
fn read_thumb_bar_call(message: u32, handle: usize) -> Option<ThumbBarCall> {
    if handle == 0 {
        return match message {
            TBL_THUMBNAIL_TOOLTIP => Some(ThumbBarCall::Tooltip(None)),
            TBL_THUMBNAIL_CLIP => Some(ThumbBarCall::Clip(None)),
            TBL_THUMBBAR_IMAGELIST => Some(ThumbBarCall::Images(Vec::new())),
            _ => None,
        };
    }
    let bytes = read_shared(handle)?;
    match message {
        TBL_THUMBBAR_ADD => Some(ThumbBarCall::Add(parse_buttons(&bytes))),
        TBL_THUMBBAR_UPDATE => Some(ThumbBarCall::Update(parse_buttons(&bytes))),
        TBL_THUMBBAR_IMAGELIST => Some(ThumbBarCall::Images(image_list_pixels(&bytes))),
        TBL_THUMBNAIL_TOOLTIP => Some(ThumbBarCall::Tooltip(Some(read_wide(&bytes, 0, bytes.len() / 2)))),
        TBL_THUMBNAIL_CLIP if bytes.len() >= 16 => Some(ThumbBarCall::Clip(Some(Rect {
            left: i32_at(&bytes, 0),
            top: i32_at(&bytes, 4),
            right: i32_at(&bytes, 8),
            bottom: i32_at(&bytes, 12),
        }))),
        _ => None,
    }
}

/// A thumbnail toolbar button was clicked: WM_COMMAND with THBN_CLICKED and the button's id, as
/// Explorer sends it.
pub fn click_thumb_button(hwnd: isize, id: u32) {
    unsafe {
        // The app usually brings its window forward or opens one; let it, as for tray icons.
        let _ = AllowSetForegroundWindow(window_pid(super::win32::from_key(hwnd)));
        let wparam = ((0x1800u32 << 16) | (id & 0xffff)) as usize;
        let _ = PostMessageW(super::win32::from_key(hwnd), WM_COMMAND, WPARAM(wparam), LPARAM(0));
    }
}

// ---------------------------------------------------------------- the host windows, on their thread

/// The window roles of Explorer's tray tree, as the classes apps and ITaskbarList look for.
const TRAY: isize = 1;
const NOTIFY: isize = 2;
const REBAR: isize = 3;
const TASK_SW: isize = 4;
const TASK_LIST: isize = 5;

fn find_child(parent: HWND, class: PCWSTR) -> Option<HWND> {
    unsafe { FindWindowExW(parent, HWND::default(), class, PCWSTR::null()) }
        .ok()
        .filter(|h| !h.is_invalid())
}

/// Explorer's own Shell_TrayWnd: the first of that class not owned by this process.
fn explorer_tray() -> Option<HWND> {
    let own = unsafe { GetCurrentProcessId() };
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

/// The window of Explorer's tree with the same role (where a message is forwarded).
fn twin(role: isize) -> Option<HWND> {
    let tray = explorer_tray()?;
    match role {
        TRAY => Some(tray),
        NOTIFY => find_child(tray, w!("TrayNotifyWnd")),
        REBAR => find_child(tray, w!("ReBarWindow32")),
        TASK_SW => find_child(find_child(tray, w!("ReBarWindow32"))?, w!("MSTaskSwWClass")),
        TASK_LIST => find_child(
            find_child(find_child(tray, w!("ReBarWindow32"))?, w!("MSTaskSwWClass"))?,
            w!("MSTaskListWClass"),
        ),
        _ => None,
    }
}

/// Sends a message on to Explorer's twin window and returns its answer (0 when it has none).
fn forward(role: isize, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(target) = twin(role) else { return LRESULT(0) };
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(target, msg, wp, lp, SMTO_ABORTIFHUNG, 2000, Some(&mut result));
    }
    LRESULT(result as isize)
}

/// Puts our tray first among the Shell_TrayWnd windows again (FindWindow returns the topmost one).
fn keep_tray_on_top() {
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    if tray == 0 || ROUTING.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        let first = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default();
        if first.0 as isize != tray {
            let _ = SetWindowPos(
                HWND(tray as *mut c_void),
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            );
        }
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let role = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    match msg {
        WM_COPYDATA_MSG if role == TRAY && lp.0 != 0 => {
            let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            if cds.dwData != 1 {
                // AppBar and icon-rect calls: Explorer answers them.
                return forward(role, msg, wp, lp);
            }
            let data = if cds.lpData.is_null() {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
            };
            if let Some(mut parsed) = parse_tray_data(data) {
                // SHELLTRAYDATA: NOTIFYICONDATA at 8, its uFlags at 20 (NIF_ICON 2), its 32-bit hIcon at 28.
                // Read now: apps destroy their icon right after Shell_NotifyIcon returns.
                if parsed.flags & 0x2 != 0 {
                    parsed.icon = icon_pixels(hicon(u32_at(data, 28)));
                }
                if DEBUG.load(Ordering::Relaxed) {
                    crate::log::write(format_args!(
                        "[tray] {} {} {} {}",
                        parsed.message, parsed.hwnd, parsed.uid, parsed.tip
                    ));
                }
                // Explorer keeps its copy, so its own flyouts and a crash of the dock lose nothing.
                forward(role, msg, wp, lp);
                emit(HostEvent::NotifyIcon(parsed));
            } else {
                forward(role, msg, wp, lp);
            }
            // NIM_* gets 1 at once, as Explorer answers.
            LRESULT(1)
        }
        WM_COPYDATA_MSG => forward(role, msg, wp, lp),
        m if (WM_USER_MSG..=0xbfff).contains(&m) => {
            let band = role == TASK_SW || role == TASK_LIST;
            if band && THUMBBAR_MESSAGES.contains(&m) {
                // The app waits while its shared memory is read (it frees the block once answered).
                let handle = lp.0 as u32 as usize;
                let call = read_thumb_bar_call(m, handle);
                if DEBUG.load(Ordering::Relaxed) {
                    crate::log::write(format_args!("[tray] thumbbar 0x{m:x} w={}", wp.0));
                }
                let ok = call.is_some();
                if let Some(call) = call {
                    emit(HostEvent::Taskband(TaskbandMessage {
                        msg: m,
                        wparam: wp.0,
                        lparam: handle as isize,
                        icon: None,
                        thumb_bar: Some(call),
                    }));
                }
                // Non-zero: the call succeeded (0 fails it with ERROR_TIMEOUT).
                return LRESULT(ok as isize);
            }
            // SetOverlayIcon: lParam is the badge HICON, read before the app gets its answer.
            let icon = (band && m == TBL_SET_OVERLAY_ICON && lp.0 != 0)
                .then(|| icon_pixels(hicon(lp.0 as u32)))
                .flatten();
            let answer = forward(role, msg, wp, lp);
            if band {
                emit(HostEvent::Taskband(TaskbandMessage {
                    msg: m,
                    wparam: wp.0,
                    lparam: lp.0,
                    icon,
                    thumb_bar: None,
                }));
            }
            answer
        }
        WM_TIMER if wp.0 == KEEP_FIRST_TIMER => {
            keep_tray_on_top();
            LRESULT(0)
        }
        WM_HOST_QUIT => {
            unsafe {
                let _ = DestroyWindow(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Creates a window of `class` with the host's window procedure. A class this process already has
/// (comctl32's ReBarWindow32) is used as it is and the window subclassed.
fn host_window(class: PCWSTR, role: isize, parent: HWND, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE) -> Option<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        let registered = RegisterClassW(&wc) != 0;
        let hwnd = CreateWindowExW(
            ex,
            class,
            PCWSTR::null(),
            style,
            0,
            0,
            0,
            0,
            parent,
            HMENU::default(),
            instance,
            None,
        )
        .ok()?;
        if !registered {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, host_proc as *const () as isize);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, role);
        // Medium-integrity apps reach us anyway; this lets sandboxed (low-integrity) ones in too.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA_MSG, MSGFLT_ALLOW, None);
        Some(hwnd)
    }
}

/// The host thread: Explorer's tray tree, then GetMessage until asked to quit.
fn host_thread(ready: std::sync::mpsc::Sender<Option<(u32, isize)>>) {
    // WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST: first among the Shell_TrayWnd windows.
    let Some(tray) = host_window(
        w!("Shell_TrayWnd"),
        TRAY,
        HWND::default(),
        WS_POPUP,
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
    ) else {
        let _ = ready.send(None);
        return;
    };
    let child = WS_CHILD;
    let none = WINDOW_EX_STYLE(0);
    let _ = host_window(w!("TrayNotifyWnd"), NOTIFY, tray, child, none);
    let band = host_window(w!("ReBarWindow32"), REBAR, tray, child, none)
        .and_then(|rebar| host_window(w!("MSTaskSwWClass"), TASK_SW, rebar, child, none));
    if let Some(band) = band {
        let _ = host_window(w!("MSTaskListWClass"), TASK_LIST, band, child, none);
        unsafe {
            // ITaskbarList finds the task band through this property of the tray window.
            let _ = SetPropW(tray, w!("TaskbandHWND"), HANDLE(band.0));
        }
    }
    TRAY_HWND.store(tray.0 as isize, Ordering::Relaxed);
    unsafe {
        // keepFirst: Windows raises no event when a hidden window loses that place.
        SetTimer(tray, KEEP_FIRST_TIMER, 250, None);
    }
    let _ = ready.send(Some((unsafe { GetCurrentThreadId() }, tray.0 as isize)));
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    TRAY_HWND.store(0, Ordering::Relaxed);
}

/// Asks every app to (re)add its notification icons; they arrive at whichever tray is on top.
pub fn broadcast_taskbar_created() {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
    }
}

/// Tells windows their taskbar button exists, as Explorer does: apps then (re)set overlays.
pub fn broadcast_taskbar_button_created(hwnds: &[isize]) {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
        for &h in hwnds {
            let _ = SendNotifyMessageW(super::win32::from_key(h), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Starts hosting; `handler` gets what arrives, on the UI thread.
pub fn start_tray_host(handler: impl Fn(HostEvent) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(handler)));
    if HOST.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    DEBUG.store(std::env::var_os("TRAY_DEBUG").is_some(), Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .name("tray-host".into())
        .spawn(move || host_thread(tx))
        .is_err()
    {
        return;
    }
    let Ok(Some((thread, tray))) = rx.recv() else {
        crate::log::write(format_args!("[tray] the host windows could not be created"));
        return;
    };
    *HOST.lock().unwrap_or_else(|e| e.into_inner()) = Some((thread, tray));
    let reannounced = Cell::new(false);
    // The dock's own AppBar calls go straight to Explorer: our tray drops to the bottom of the
    // z-order for the call, so FindWindow("Shell_TrayWnd") inside SHAppBarMessage finds Explorer's.
    set_app_bar_route(Some(Box::new(move |call| {
        ROUTING.store(true, Ordering::Relaxed);
        unsafe {
            let _ = SetWindowPos(
                HWND(tray as *mut c_void),
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            );
        }
        let answer = call();
        ROUTING.store(false, Ordering::Relaxed);
        keep_tray_on_top();
        // Icons added while our tray was out of the way (apps answering the startup broadcast) went
        // to Explorer only: ask again once things settle, so none goes missing here. Once only:
        // TaskbarCreated makes apps re-add their icons, Explorer then shows its taskbar, the dock
        // hides it again with another AppBar call, and a broadcast after every call kept that loop
        // going.
        if !reannounced.replace(true) {
            if let Some(t) = REANNOUNCE.with(Cell::take) {
                rt::clear(t);
            }
            REANNOUNCE.with(|r| r.set(Some(rt::set_timeout(1500, broadcast_taskbar_created))));
        }
        answer
    })));
    keep_tray_on_top();
    broadcast_taskbar_created();
}

pub fn stop_tray_host() {
    set_app_bar_route(None);
    if let Some(t) = REANNOUNCE.with(Cell::take) {
        rt::clear(t);
    }
    HANDLER.with(|h| *h.borrow_mut() = None);
    if let Some((_, tray)) = HOST.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe {
            let _ = PostMessageW(HWND(tray as *mut c_void), WM_HOST_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------- talking to icon owners

pub fn window_alive(hwnd: isize) -> bool {
    unsafe { IsWindow(super::win32::from_key(hwnd)).as_bool() }
}

pub const NIN_SELECT: u32 = WM_USER_MSG;
/// NOTIFYICON_VERSION_4: the pointer rests on the icon (the app draws its own popup) / left it.
pub const NIN_POPUPOPEN: u32 = WM_USER_MSG + 6;
pub const NIN_POPUPCLOSE: u32 = WM_USER_MSG + 7;
/// uFlags bit: a version-4 icon asks for the standard tooltip (szTip) instead of NIN_POPUPOPEN.
pub const NIF_SHOWTIP: u32 = 0x80;

/// What talking to an icon's owner needs.
#[derive(Clone, Copy, Debug)]
pub struct IconTarget {
    pub hwnd: isize,
    pub uid: u32,
    pub callback: u32,
    pub version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconButton {
    Left,
    Right,
    Double,
}

fn allow_foreground(hwnd: isize) {
    unsafe {
        // The app usually brings a window forward in answer; let it (ASFW_ANY also covers helpers
        // of the owner process). This only works while the dock is the foreground app.
        let _ = AllowSetForegroundWindow(window_pid(super::win32::from_key(hwnd)));
        let _ = AllowSetForegroundWindow(u32::MAX);
    }
}

/// Plays a click on an icon to its owner the way Explorer does: button down and up, then
/// NIN_SELECT / WM_CONTEXTMENU for version-4 icons, which take the anchor point in wParam.
pub fn click_icon(icon: IconTarget, button: IconButton, at: (i32, i32)) {
    if icon.callback == 0 {
        return;
    }
    allow_foreground(icon.hwnd);
    let v4 = icon.version >= 4;
    let wparam = if v4 {
        (((at.1 & 0xffff) << 16) | (at.0 & 0xffff)) as u32 as usize
    } else {
        icon.uid as usize
    };
    let hwnd = super::win32::from_key(icon.hwnd);
    let send = |event: u32| {
        let lparam = if v4 {
            (((icon.uid & 0xffff) << 16) | event) as isize
        } else {
            event as isize
        };
        unsafe {
            let _ = SendNotifyMessageW(hwnd, icon.callback, WPARAM(wparam), LPARAM(lparam));
        }
    };
    send(WM_MOUSEMOVE);
    match button {
        IconButton::Right => {
            send(WM_RBUTTONDOWN);
            send(WM_RBUTTONUP);
            if v4 {
                send(WM_CONTEXTMENU);
            }
        }
        IconButton::Double => {
            send(WM_LBUTTONDOWN);
            send(WM_LBUTTONUP);
            send(WM_LBUTTONDBLCLK);
            send(WM_LBUTTONUP);
        }
        IconButton::Left => {
            send(WM_LBUTTONDOWN);
            send(WM_LBUTTONUP);
            if v4 {
                send(NIN_SELECT);
            }
        }
    }
}

/// Tells a version-4 icon's owner that the pointer rests on it (open) or left it (close), as
/// Explorer does for icons added without NIF_SHOWTIP. Older icons get no popup messages.
pub fn popup_icon(icon: IconTarget, open: bool, at: (i32, i32)) {
    if icon.callback == 0 || icon.version < 4 {
        return;
    }
    // The popup may take the foreground (some apps activate it): allowed as for a click.
    if open {
        allow_foreground(icon.hwnd);
    }
    let wparam = (((at.1 & 0xffff) << 16) | (at.0 & 0xffff)) as u32 as usize;
    let lparam = (((icon.uid & 0xffff) << 16) | if open { NIN_POPUPOPEN } else { NIN_POPUPCLOSE }) as isize;
    unsafe {
        let _ = SendNotifyMessageW(
            super::win32::from_key(icon.hwnd),
            icon.callback,
            WPARAM(wparam),
            LPARAM(lparam),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shell_tray_data() {
        let mut b = vec![0u8; 8 + 956];
        b[0..4].copy_from_slice(&0x3475_3423u32.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[12..16].copy_from_slice(&0x1234u32.to_le_bytes());
        b[16..20].copy_from_slice(&7u32.to_le_bytes());
        b[20..24].copy_from_slice(&0x5u32.to_le_bytes());
        for (i, u) in "Volume".encode_utf16().enumerate() {
            b[8 + 24 + i * 2..8 + 26 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        b[8 + 936] = 0x73;
        let m = parse_tray_data(&b).unwrap();
        assert_eq!((m.message, m.hwnd, m.uid, m.flags), (1, 0x1234, 7, 5));
        assert_eq!(m.tip, "Volume");
        assert_eq!(m.guid, "00000073-0000-0000-0000-000000000000");
        assert!(parse_tray_data(&b[..20]).is_none());
    }
}
