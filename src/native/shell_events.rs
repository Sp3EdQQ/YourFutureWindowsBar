//! Port of `src/native/shell-events.ts`: event-driven signals from Windows, the same ones the real
//! taskbar listens to. Nothing is polled.
//!  - ABN_FULLSCREENAPP: Explorer tells every AppBar when a full-screen app takes a monitor.
//!  - Shell hook (RegisterShellHookWindow): windows created/destroyed/activated, titles redrawn,
//!    rude (full-screen) apps, HSHELL_FLASH, HSHELL_LANGUAGE, unhandled WM_APPCOMMANDs.
//!  - WinEvents: foreground changes, the foreground window moving, windows minimized/restored or
//!    cloaked, Explorer showing its own taskbar again; more while someone holds them.
//!  - Broadcasts to top-level windows: WM_SETTINGCHANGE, WM_POWERBROADCAST, WM_DISPLAYCHANGE,
//!    WM_TIMECHANGE, WM_ENDSESSION, "TaskbarCreated"; session lock, power settings, the shell's
//!    change notifications (Recycle Bin, free space), IP address changes.
//!  - Change notifications on the registry keys and folders the taskbar reads.
//!
//! Tarve ran these on native threads of its own; here the window and the WinEvent hooks live on
//! the UI thread (out-of-context hooks are delivered to its message loop), the registry and folder
//! waits on one watcher thread, and IP changes arrive on the system thread pool.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{BOOL, BOOLEAN, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, NotifyUnicastIpAddressChange,
};
use windows::Win32::Networking::WinSock::AF_INET;
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE, FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    GetDriveTypeW, GetLogicalDrives,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    REG_NOTIFY_THREAD_AGNOSTIC, RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ABM_NEW, ABM_REMOVE, APPBARDATA, ILCreateFromPathW, SHAppBarMessage, SHChangeNotification_Lock,
    SHChangeNotification_Unlock, SHChangeNotifyEntry, SHChangeNotifyRegister, SHGetSpecialFolderLocation,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GA_ROOT, GetAncestor, GetForegroundWindow, GetShellWindow, HMENU, RegisterClassW,
    RegisterShellHookWindow, RegisterWindowMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_DISPLAYCHANGE,
    WM_ENDSESSION, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{GUID, PCWSTR, w};

use super::wide::{encode_wide, pcwstr};
use super::win32::{cursor_pos, from_key, key, top_window_at, window_class, window_pid};
use crate::rt;
use crate::util::{Listeners, Unsub, subscribe};

/// Registry keys (HKCU) and folders watched for changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WatchId {
    Taskband,
    Pinned,
    Advanced,
    Search,
    Personalize,
    Dwm,
    NotifyIcons,
    Notifications,
    ClaudeProjects,
    CodexSessions,
    Opencode,
    /// Night Light's state record (`native::night_light`), while quick settings show it.
    NightLight,
}

/// What a watch waits on. A `lazy` watch is waited on only while `acquire_watch` holds it; `rest`
/// (ms) is the least time between two of its events.
#[derive(Clone, Debug)]
pub struct WatchSpec {
    pub reg: Option<String>,
    pub dir: Option<String>,
    pub subtree: bool,
    pub lazy: bool,
    pub rest: u64,
}

const ALL_WATCHES: [WatchId; 12] = [
    WatchId::Taskband,
    WatchId::Pinned,
    WatchId::Advanced,
    WatchId::Search,
    WatchId::Personalize,
    WatchId::Dwm,
    WatchId::NotifyIcons,
    WatchId::Notifications,
    WatchId::ClaudeProjects,
    WatchId::CodexSessions,
    WatchId::Opencode,
    WatchId::NightLight,
];

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn home() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

impl WatchId {
    pub fn spec(self) -> WatchSpec {
        let reg = |p: &str, subtree: bool| WatchSpec {
            reg: Some(p.into()),
            dir: None,
            subtree,
            lazy: false,
            rest: 0,
        };
        let dir = |p: String, subtree: bool| WatchSpec {
            reg: None,
            dir: Some(p),
            subtree,
            lazy: false,
            rest: 0,
        };
        let lazy = |mut s: WatchSpec| {
            s.lazy = true;
            s.rest = 10_000;
            s
        };
        let or = |a: String, b: String| if a.is_empty() { b } else { a };
        match self {
            WatchId::Taskband => reg(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband",
                false,
            ),
            WatchId::Pinned => dir(
                format!(
                    "{}\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar",
                    env("APPDATA")
                ),
                false,
            ),
            // Subtree: the developer settings (End task) live in Advanced\TaskbarDeveloperSettings.
            WatchId::Advanced => reg("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", true),
            WatchId::Search => reg("Software\\Microsoft\\Windows\\CurrentVersion\\Search", false),
            WatchId::Personalize => reg(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                false,
            ),
            WatchId::Dwm => reg("Software\\Microsoft\\Windows\\DWM", false),
            WatchId::NotifyIcons => reg("Control Panel\\NotifyIconSettings", true),
            WatchId::Notifications => dir(
                format!("{}\\Microsoft\\Windows\\Notifications", env("LOCALAPPDATA")),
                false,
            ),
            // The local logs the AI widgets read (ai-usage).
            WatchId::ClaudeProjects => lazy(dir(
                format!(
                    "{}\\projects",
                    or(env("CLAUDE_CONFIG_DIR"), format!("{}\\.claude", home()))
                ),
                true,
            )),
            WatchId::CodexSessions => lazy(dir(
                format!("{}\\sessions", or(env("CODEX_HOME"), format!("{}\\.codex", home()))),
                true,
            )),
            WatchId::NightLight => WatchSpec {
                lazy: true,
                ..reg(super::night_light::STATE_KEY, false)
            },
            WatchId::Opencode => lazy(dir(
                format!(
                    "{}\\opencode",
                    or(env("XDG_DATA_HOME"), format!("{}\\.local\\share", home()))
                ),
                false,
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShellEvent {
    Fullscreen {
        on: bool,
    },
    Shell {
        code: u32,
        hwnd: isize,
    },
    Foreground {
        hwnd: isize,
    },
    Moved {
        hwnd: isize,
    },
    /// A window was minimized, restored, cloaked or uncloaked.
    WindowState {
        hwnd: isize,
    },
    /// WM_SETTINGCHANGE: wParam the SPI_* action (0 for a named area), area the lParam string.
    Setting {
        action: u32,
        area: String,
    },
    /// The power source or the battery's charge changed.
    Power,
    /// The built-in panel's brightness changed, 0..100.
    Brightness {
        level: u32,
    },
    /// The console display turned off or on (dimmed counts as on).
    Screen {
        on: bool,
    },
    /// The session was locked or unlocked.
    Session {
        locked: bool,
    },
    RecycleBin,
    FreeSpace,
    /// A window passed to `watch_destroyed` was destroyed.
    Destroyed {
        hwnd: isize,
    },
    /// A standard popup menu opened or closed (while `watch_menu_popups` holds it).
    MenuPopup {
        start: bool,
    },
    /// The pointer moved off the top-level window given to `watch_pointer_leave`.
    PointerLeft {
        owner: isize,
    },
    /// The first pointer or caret movement after `await_input`.
    Input,
    Display,
    /// Explorer restarted (a new Explorer process announced TaskbarCreated).
    ExplorerRestarted,
    /// Explorer showed its own taskbar window.
    TrayShown,
    /// The system time or time zone was set.
    Time,
    /// The PC woke from sleep or hibernation.
    Resume,
    /// An IP address was added, removed or changed.
    Network,
    /// The foreground window scrolled (while `watch_scrolled` holds it).
    Scrolled,
    /// The session is ending: the process is killed right after.
    SessionEnd,
    /// A device was added or removed (WM_DEVICECHANGE DBT_DEVNODES_CHANGED, broadcast to
    /// top-level windows; Windows sends a burst of them per device).
    DeviceNodes,
    Changed {
        id: WatchId,
    },
}

pub mod hshell {
    pub const WINDOWCREATED: u32 = 1;
    pub const WINDOWDESTROYED: u32 = 2;
    pub const WINDOWACTIVATED: u32 = 4;
    pub const REDRAW: u32 = 6;
    pub const LANGUAGE: u32 = 8;
    /// A WM_APPCOMMAND no window handled; hwnd carries its lParam.
    pub const APPCOMMAND: u32 = 12;
    pub const RUDEAPPACTIVATED: u32 = 0x8004;
    pub const FLASH: u32 = 0x8006;
}
pub const SPI_SETDESKWALLPAPER: u32 = 0x14;
pub const SPI_SETWORKAREA: u32 = 0x2f;

const APPBAR_CALLBACK: u32 = 0x8000 + 0x51;
const MSG_RECYCLE: u32 = 0x8070;
const MSG_FREESPACE: u32 = 0x8071;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const OBJID_CURSOR: i32 = -9;
const OBJID_CARET: i32 = -8;

/// main's handler, which sees every event before the listeners.
type Sink = Rc<dyn Fn(&ShellEvent)>;

thread_local! {
    static LISTENERS: Listeners<ShellEvent> = Listeners::default();
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

fn emit(event: ShellEvent) {
    let sink = SINK.with(|s| s.borrow().clone());
    if let Some(sink) = sink {
        rt::guard("shell-events", || sink(&event));
    }
    LISTENERS.with(|l| l.emit(&event));
}

/// Listens to every shell event; returns the unsubscribe function.
pub fn on_shell_event(f: impl Fn(&ShellEvent) + 'static) -> Unsub {
    subscribe(&LISTENERS, f)
}

/// Runs `f` after a watched key or folder changed, once per burst (writers touch several values in
/// a row); returns the unsubscribe function.
pub fn on_watch_change(ids: &[WatchId], f: impl Fn() + 'static, settle_ms: u64) -> Unsub {
    let ids: Vec<WatchId> = ids.to_vec();
    let timer: Rc<Cell<Option<rt::TimerId>>> = Rc::new(Cell::new(None));
    let f = Rc::new(f);
    let t = timer.clone();
    let off = on_shell_event(move |e| {
        let ShellEvent::Changed { id } = e else { return };
        if !ids.contains(id) {
            return;
        }
        rt::clear_slot(&t);
        let f = f.clone();
        let slot = t.clone();
        t.set(Some(rt::set_timeout(settle_ms, move || {
            slot.set(None);
            f();
        })));
    });
    Box::new(move || {
        rt::clear_slot(&timer);
        off();
    })
}

/// Follows whether a window matching `test` (Start, a shell flyout) is in front. `recently(ms)` is
/// true while one is, or for `ms` after it lost the foreground: clicking the dock takes the focus
/// from it before the click handler runs, as with the taskbar's buttons.
pub struct Follow {
    in_front: Cell<bool>,
    left_at: Cell<Option<Instant>>,
}

impl Follow {
    pub fn recently(&self, ms: u64) -> bool {
        self.in_front.get()
            || self
                .left_at
                .get()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(ms))
    }
    pub fn reset(&self) {
        self.in_front.set(false);
        self.left_at.set(None);
    }
}

pub fn follow_foreground(
    test: impl Fn(isize) -> bool + 'static,
    current: Option<isize>,
    on_change: Option<Box<dyn Fn(bool)>>,
) -> Rc<Follow> {
    let follow = Rc::new(Follow {
        in_front: Cell::new(current.is_some_and(&test)),
        left_at: Cell::new(None),
    });
    let f = follow.clone();
    std::mem::forget(on_shell_event(move |e| {
        let ShellEvent::Foreground { hwnd } = e else { return };
        let next = *hwnd != 0 && test(*hwnd);
        if f.in_front.get() && !next {
            f.left_at.set(Some(Instant::now()));
        }
        if next != f.in_front.get()
            && let Some(cb) = &on_change
        {
            cb(next);
        }
        f.in_front.set(next);
    }));
    follow
}

// ---------------------------------------------------------------- WinEvent hooks

type HookHandler = Rc<dyn Fn(u32, HWND, i32)>;

thread_local! {
    static HOOKS: RefCell<HashMap<isize, HookHandler>> = RefCell::new(HashMap::new());
}

unsafe extern "system" fn win_event(
    hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let handler = HOOKS.with(|h| h.borrow().get(&(hook.0 as isize)).cloned());
    if let Some(handler) = handler {
        rt::guard("win-event", || handler(event, hwnd, id_object));
    }
}

/// A set of out-of-context WinEvent hooks with one handler; unhooked on drop.
struct Hook(Vec<HWINEVENTHOOK>);

impl Drop for Hook {
    fn drop(&mut self) {
        for h in &self.0 {
            HOOKS.with(|m| m.borrow_mut().remove(&(h.0 as isize)));
            unsafe {
                let _ = UnhookWinEvent(*h);
            }
        }
    }
}

/// Hooks the event ranges (`(min, max)`), on a process and/or thread (0 = all).
fn hook(
    ranges: &[(u32, u32)],
    pid: u32,
    thread: u32,
    skip_own: bool,
    handler: impl Fn(u32, HWND, i32) + 'static,
) -> Option<Hook> {
    let handler: HookHandler = Rc::new(handler);
    let mut flags = WINEVENT_OUTOFCONTEXT;
    if skip_own {
        flags |= WINEVENT_SKIPOWNPROCESS;
    }
    let mut handles = Vec::new();
    for &(min, max) in ranges {
        let h = unsafe { SetWinEventHook(min, max, None, Some(win_event), pid, thread, flags) };
        if h.is_invalid() {
            // A thread that ended between the check and the hook: undo the rest.
            drop(Hook(handles));
            return None;
        }
        HOOKS.with(|m| m.borrow_mut().insert(h.0 as isize, handler.clone()));
        handles.push(h);
    }
    Some(Hook(handles))
}

/// The thread that owns `hwnd` (0 when gone) and its process.
fn owner(hwnd: isize) -> (u32, u32) {
    if hwnd == 0 {
        return (0, 0);
    }
    let mut pid = 0u32;
    let thread =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(from_key(hwnd), Some(&mut pid)) };
    (thread, pid)
}

fn foreground() -> isize {
    key(unsafe { GetForegroundWindow() })
}

#[derive(Default)]
struct Hooks {
    core: Option<HWND>,
    started: Vec<Hook>,
    // Held while someone asks.
    destroy_watched: HashMap<isize, u32>,
    destroy_hook: Option<Hook>,
    destroy_threads: Vec<u32>,
    pointer_owners: HashMap<isize, u32>,
    awaiting_input: bool,
    pointer_hook: Option<Hook>,
    menu_users: u32,
    menu_hook: Option<Hook>,
    scroll_users: u32,
    scroll_hook: Option<Hook>,
    scroll_last: Option<Instant>,
    scroll_timer: Option<rt::TimerId>,
    // Scoped to a thread or process that changes.
    move_hook: Option<Hook>,
    move_thread: u32,
    show_hook: Option<Hook>,
    explorer: u32,
    taskbar_created: u32,
    shellhook: u32,
}

thread_local! {
    static H: RefCell<Hooks> = RefCell::new(Hooks::default());
}

fn started() -> bool {
    H.with(|h| h.borrow().core.is_some())
}

/// EVENT_OBJECT_DESTROY hooked on the threads that own the watched windows only.
fn sync_destroy_hook() {
    if !started() {
        return;
    }
    // A window can die without its EVENT_OBJECT_DESTROY reaching us (process killed, Explorer
    // restarting): drop and report it here, since one dead thread would fail the whole hook.
    let dead: Vec<isize> = H.with(|h| {
        let h = h.borrow();
        h.destroy_watched
            .iter()
            .filter(|(hwnd, thread)| owner(**hwnd).0 != **thread)
            .map(|(hwnd, _)| *hwnd)
            .collect()
    });
    for hwnd in dead {
        H.with(|h| h.borrow_mut().destroy_watched.remove(&hwnd));
        rt::set_timeout(0, move || emit(ShellEvent::Destroyed { hwnd }));
    }
    let mut threads: Vec<u32> = H.with(|h| {
        h.borrow()
            .destroy_watched
            .values()
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    });
    threads.sort_unstable();
    if H.with(|h| h.borrow().destroy_threads == threads) {
        return;
    }
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.destroy_threads = threads.clone();
        h.destroy_hook = None;
    });
    let mut hooks = Vec::new();
    let mut failed = false;
    for &thread in &threads {
        match hook(&[(0x8001, 0x8001)], 0, thread, false, |_, hwnd, id_object| {
            let hwnd = key(hwnd);
            if id_object != 0 || !H.with(|h| h.borrow_mut().destroy_watched.remove(&hwnd).is_some()) {
                return;
            }
            emit(ShellEvent::Destroyed { hwnd });
            rt::set_timeout(0, sync_destroy_hook);
        }) {
            Some(h) => hooks.push(h),
            None => failed = true,
        }
    }
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.destroy_hook = if hooks.is_empty() {
            None
        } else {
            Some(Hook(
                hooks.into_iter().flat_map(|mut k| std::mem::take(&mut k.0)).collect(),
            ))
        };
        // A thread can still end between the check and the hook: try again on the next change.
        if failed {
            h.destroy_threads.clear();
        }
    });
}

/// The windows whose destruction should be reported (`Destroyed`); hidden windows count too,
/// which the shell hook never reports. The dock's own windows are not reported.
pub fn watch_destroyed(hwnds: impl IntoIterator<Item = isize>) {
    let next: HashSet<isize> = hwnds.into_iter().filter(|h| *h != 0).collect();
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.destroy_watched.retain(|hwnd, _| next.contains(hwnd));
        for &hwnd in &next {
            if h.destroy_watched.contains_key(&hwnd) {
                continue;
            }
            let (thread, pid) = owner(hwnd);
            if thread != 0 && pid != std::process::id() {
                h.destroy_watched.insert(hwnd, thread);
            }
        }
    });
    sync_destroy_hook();
}

/// EVENT_OBJECT_LOCATIONCHANGE everywhere, while someone waits for input or a pointer leave.
fn sync_pointer_hook() {
    if !started() {
        return;
    }
    let (want, have) = H.with(|h| {
        let h = h.borrow();
        (
            h.awaiting_input || !h.pointer_owners.is_empty(),
            h.pointer_hook.is_some(),
        )
    });
    if want && !have {
        let hk = hook(&[(0x800b, 0x800b)], 0, 0, false, |_, _, id_object| {
            on_pointer(id_object)
        });
        H.with(|h| h.borrow_mut().pointer_hook = hk);
    } else if !want && have {
        H.with(|h| h.borrow_mut().pointer_hook = None);
    }
}

fn on_pointer(id_object: i32) {
    if id_object != OBJID_CURSOR && id_object != OBJID_CARET {
        return;
    }
    if H.with(|h| std::mem::replace(&mut h.borrow_mut().awaiting_input, false)) {
        emit(ShellEvent::Input);
    }
    if id_object == OBJID_CURSOR {
        let owners: Vec<isize> = H.with(|h| h.borrow().pointer_owners.keys().copied().collect());
        if !owners.is_empty() {
            let (x, y) = cursor_pos();
            let root = top_window_at(x, y).map(key).unwrap_or(0);
            for o in owners {
                if o == root {
                    continue;
                }
                H.with(|h| h.borrow_mut().pointer_owners.remove(&o));
                emit(ShellEvent::PointerLeft { owner: o });
            }
        }
    }
    rt::set_timeout(0, sync_pointer_hook);
}

/// Reports `PointerLeft { owner }` once the pointer moves over another top-level window. Returns
/// the cancel function.
pub fn watch_pointer_leave(owner: isize) -> Unsub {
    H.with(|h| *h.borrow_mut().pointer_owners.entry(owner).or_insert(0) += 1);
    sync_pointer_hook();
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        H.with(|h| {
            let mut h = h.borrow_mut();
            if let Some(n) = h.pointer_owners.get_mut(&owner) {
                *n -= 1;
                if *n == 0 {
                    h.pointer_owners.remove(&owner);
                }
            }
        });
        sync_pointer_hook();
    })
}

/// Reports `Input` once, at the next pointer or caret movement.
pub fn await_input() {
    if H.with(|h| std::mem::replace(&mut h.borrow_mut().awaiting_input, true)) {
        return;
    }
    sync_pointer_hook();
}

fn sync_menu_hook() {
    if !started() {
        return;
    }
    let (users, have) = H.with(|h| (h.borrow().menu_users, h.borrow().menu_hook.is_some()));
    if users > 0 && !have {
        // EVENT_SYSTEM_MENUPOPUPSTART..END
        let hk = hook(&[(0x0006, 0x0007)], 0, 0, true, |event, _, _| {
            emit(ShellEvent::MenuPopup { start: event == 0x0006 })
        });
        H.with(|h| h.borrow_mut().menu_hook = hk);
    } else if users == 0 && have {
        H.with(|h| h.borrow_mut().menu_hook = None);
    }
}

/// Holds the `MenuPopup` events; returns the release function.
pub fn watch_menu_popups() -> Unsub {
    H.with(|h| h.borrow_mut().menu_users += 1);
    sync_menu_hook();
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        H.with(|h| h.borrow_mut().menu_users -= 1);
        sync_menu_hook();
    })
}

const SCROLL_REST_MS: u64 = 100;

fn post_scroll() {
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.scroll_timer = None;
        h.scroll_last = Some(Instant::now());
    });
    emit(ShellEvent::Scrolled);
}

fn on_scroll(hwnd: HWND) {
    let target = key(hwnd);
    if target == 0 {
        return;
    }
    let fg = foreground();
    if fg == 0 || (target != fg && key(unsafe { GetAncestor(hwnd, GA_ROOT) }) != fg) {
        return;
    }
    let wait = H.with(|h| {
        let h = h.borrow();
        h.scroll_last
            .map_or(0, |t| SCROLL_REST_MS.saturating_sub(t.elapsed().as_millis() as u64))
    });
    if wait == 0 {
        post_scroll();
    } else if H.with(|h| h.borrow().scroll_timer.is_none()) {
        let id = rt::set_timeout(wait, post_scroll);
        H.with(|h| h.borrow_mut().scroll_timer = Some(id));
    }
}

fn sync_scroll_hook() {
    if !started() {
        return;
    }
    let (users, have) = H.with(|h| (h.borrow().scroll_users, h.borrow().scroll_hook.is_some()));
    if users > 0 && !have {
        // EVENT_OBJECT_CONTENTSCROLLED; EVENT_SYSTEM_SCROLLINGEND.
        let hk = hook(&[(0x8015, 0x8015), (0x0013, 0x0013)], 0, 0, true, |_, hwnd, _| {
            on_scroll(hwnd)
        });
        H.with(|h| h.borrow_mut().scroll_hook = hk);
    } else if users == 0 && have {
        H.with(|h| {
            let mut h = h.borrow_mut();
            h.scroll_hook = None;
            if let Some(t) = h.scroll_timer.take() {
                rt::clear(t);
            }
        });
    }
}

/// Holds the `Scrolled` events of the foreground window; returns the release function.
pub fn watch_scrolled() -> Unsub {
    H.with(|h| h.borrow_mut().scroll_users += 1);
    sync_scroll_hook();
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        H.with(|h| h.borrow_mut().scroll_users -= 1);
        sync_scroll_hook();
    })
}

/// EVENT_OBJECT_LOCATIONCHANGE of the foreground window, hooked on its thread only and moved along
/// at each foreground change.
fn follow_moves(hwnd: isize) {
    let (thread, pid) = owner(hwnd);
    let thread = if thread != 0 && pid != std::process::id() {
        thread
    } else {
        0
    };
    if H.with(|h| h.borrow().move_thread == thread) {
        return;
    }
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.move_thread = thread;
        h.move_hook = None;
    });
    if thread == 0 {
        return;
    }
    let hk = hook(&[(0x800b, 0x800b)], 0, thread, false, |_, hwnd, id_object| {
        let target = key(hwnd);
        if id_object == 0 && target != 0 && target == foreground() {
            emit(ShellEvent::Moved { hwnd: target });
        }
    });
    H.with(|h| h.borrow_mut().move_hook = hk);
}

/// EVENT_OBJECT_SHOW from Explorer's process only: its taskbar coming back. True for a new Explorer.
fn hook_explorer() -> bool {
    let shell = unsafe { GetShellWindow() };
    let pid = if shell.is_invalid() { 0 } else { window_pid(shell) };
    if pid == 0 || H.with(|h| h.borrow().explorer == pid) {
        return false;
    }
    let hk = hook(&[(0x8002, 0x8002)], pid, 0, false, |_, hwnd, id_object| {
        if id_object != 0 || hwnd.is_invalid() {
            return;
        }
        let cls = window_class(hwnd);
        if cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd" {
            emit(ShellEvent::TrayShown);
        }
    });
    H.with(|h| {
        let mut h = h.borrow_mut();
        h.explorer = pid;
        h.show_hook = hk;
    });
    true
}

// ---------------------------------------------------------------- registry and folder watches

/// The watch ids the watcher thread waits on; it rebuilds when told (CONTROL set).
static WANTED: Mutex<Vec<WatchId>> = Mutex::new(Vec::new());
static CONTROL: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static WATCH_USERS: RefCell<HashMap<WatchId, u32>> = RefCell::new(HashMap::new());
    static REST_UNTIL: RefCell<HashMap<WatchId, Instant>> = RefCell::new(HashMap::new());
    static REST_TIMERS: RefCell<HashMap<WatchId, rt::TimerId>> = RefCell::new(HashMap::new());
}

fn reg_exists(path: &str) -> bool {
    let wide = encode_wide(path);
    let mut k = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, pcwstr(&wide), 0, KEY_READ, &mut k).is_err() {
            return false;
        }
        let _ = RegCloseKey(k);
    }
    true
}

fn watch_exists(spec: &WatchSpec) -> bool {
    match (&spec.dir, &spec.reg) {
        (Some(dir), _) => std::path::Path::new(dir).exists(),
        (None, Some(reg)) => reg_exists(reg),
        _ => false,
    }
}

/// One change of a watch; a watch with `rest` reports at most one per rest, then the last held back.
fn watch_changed(id: WatchId) {
    let rest = id.spec().rest;
    if rest == 0 {
        return emit(ShellEvent::Changed { id });
    }
    let now = Instant::now();
    let until = REST_UNTIL.with(|r| r.borrow().get(&id).copied());
    if until.is_none_or(|u| now >= u) {
        REST_UNTIL.with(|r| r.borrow_mut().insert(id, now + Duration::from_millis(rest)));
        return emit(ShellEvent::Changed { id });
    }
    if REST_TIMERS.with(|t| t.borrow().contains_key(&id)) {
        return;
    }
    let wait = until.map_or(0, |u| u.saturating_duration_since(now).as_millis() as u64);
    let timer = rt::set_timeout(wait, move || {
        REST_TIMERS.with(|t| t.borrow_mut().remove(&id));
        REST_UNTIL.with(|r| r.borrow_mut().insert(id, Instant::now() + Duration::from_millis(rest)));
        emit(ShellEvent::Changed { id });
    });
    REST_TIMERS.with(|t| t.borrow_mut().insert(id, timer));
}

/// Tells the watcher thread which watches to wait on: the fixed ones that exist, and the lazy ones
/// someone holds.
fn sync_watches() {
    if !started() {
        return;
    }
    let held: HashSet<WatchId> = WATCH_USERS.with(|u| u.borrow().keys().copied().collect());
    let wanted: Vec<WatchId> = ALL_WATCHES
        .iter()
        .copied()
        .filter(|id| {
            let spec = id.spec();
            (!spec.lazy || held.contains(id)) && watch_exists(&spec)
        })
        .collect();
    *WANTED.lock().unwrap_or_else(|e| e.into_inner()) = wanted;
    start_watcher();
    let control = CONTROL.load(Ordering::Acquire);
    if control != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(control as *mut c_void));
        }
    }
}

/// Waits on a lazy watch while held; returns the release function.
pub fn acquire_watch(id: WatchId) -> Unsub {
    let first = WATCH_USERS.with(|u| {
        let mut u = u.borrow_mut();
        let n = u.entry(id).or_insert(0);
        *n += 1;
        *n == 1
    });
    if first {
        sync_watches();
    }
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        let last = WATCH_USERS.with(|u| {
            let mut u = u.borrow_mut();
            match u.get_mut(&id) {
                Some(n) if *n > 1 => {
                    *n -= 1;
                    false
                }
                _ => {
                    u.remove(&id);
                    true
                }
            }
        });
        if last {
            REST_TIMERS.with(|t| {
                if let Some(timer) = t.borrow_mut().remove(&id) {
                    rt::clear(timer);
                }
            });
            sync_watches();
        }
    })
}

enum Waiter {
    Reg { key: HKEY, event: HANDLE, subtree: bool },
    Dir(HANDLE),
}

impl Waiter {
    fn open(spec: &WatchSpec) -> Option<Waiter> {
        unsafe {
            if let Some(dir) = &spec.dir {
                // FILE_NOTIFY_CHANGE_FILE_NAME | SIZE | LAST_WRITE
                let wide = encode_wide(dir);
                let h = FindFirstChangeNotificationW(pcwstr(&wide), spec.subtree, FILE_NOTIFY_CHANGE(0x19)).ok()?;
                return Some(Waiter::Dir(h));
            }
            let reg = spec.reg.as_ref()?;
            let wide = encode_wide(reg);
            let mut k = HKEY::default();
            RegOpenKeyExW(HKEY_CURRENT_USER, pcwstr(&wide), 0, KEY_NOTIFY, &mut k)
                .ok()
                .ok()?;
            let event = CreateEventW(None, false, false, PCWSTR::null()).ok()?;
            let w = Waiter::Reg {
                key: k,
                event,
                subtree: spec.subtree,
            };
            w.arm();
            Some(w)
        }
    }

    fn handle(&self) -> HANDLE {
        match self {
            Waiter::Reg { event, .. } => *event,
            Waiter::Dir(h) => *h,
        }
    }

    /// Waits for the next change (after the first, and after each signal).
    fn arm(&self) {
        unsafe {
            match self {
                Waiter::Reg { key, event, subtree } => {
                    let _ = RegNotifyChangeKeyValue(
                        *key,
                        *subtree,
                        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                        *event,
                        true,
                    );
                }
                Waiter::Dir(h) => {
                    let _ = FindNextChangeNotification(*h);
                }
            }
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        unsafe {
            match self {
                Waiter::Reg { key, event, .. } => {
                    let _ = RegCloseKey(*key);
                    let _ = windows::Win32::Foundation::CloseHandle(*event);
                }
                Waiter::Dir(h) => {
                    let _ = FindCloseChangeNotification(*h);
                }
            }
        }
    }
}

fn start_watcher() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let control = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.expect("watch control event");
        CONTROL.store(control.0 as isize, Ordering::Release);
        let control = control.0 as isize;
        std::thread::Builder::new()
            .name("watches".into())
            .spawn(move || {
                let control = HANDLE(control as *mut c_void);
                loop {
                    let ids = WANTED.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let waiters: Vec<(WatchId, Waiter)> = ids
                        .into_iter()
                        .filter_map(|id| Waiter::open(&id.spec()).map(|w| (id, w)))
                        .take(63)
                        .collect();
                    let mut handles = vec![control];
                    handles.extend(waiters.iter().map(|(_, w)| w.handle()));
                    loop {
                        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
                        let i = r as usize;
                        if i == 0 || i >= handles.len() {
                            break; // the set changed (or a wait failed): rebuild
                        }
                        let (id, w) = &waiters[i - 1];
                        w.arm();
                        let id = *id;
                        rt::post(move || watch_changed(id));
                    }
                }
            })
            .expect("watch thread");
    });
}

// ---------------------------------------------------------------- the main window

/// GUIDs of the power settings followed (value in POWERBROADCAST_SETTING.Data).
const GUID_BATTERY_PERCENTAGE_REMAINING: GUID = GUID::from_u128(0xA7AD8041_B45A_4CAE_87A3_EECBB468A9E1);
const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5D3E9A59_E9D5_4B00_A6BD_FF34FF516548);
const GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS: GUID = GUID::from_u128(0x8FFEE2C6_2D01_46BE_ADB9_398ADDC5B4FF);
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);

unsafe extern "system" fn core_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (shellhook, taskbar_created) = H.with(|h| {
        let h = h.borrow();
        (h.shellhook, h.taskbar_created)
    });
    let code = wp.0 as u32;
    match msg {
        m if m == shellhook && m != 0 => {
            emit(ShellEvent::Shell {
                code: code & 0xffff,
                hwnd: lp.0,
            });
        }
        APPBAR_CALLBACK => {
            if code == 2 {
                // ABN_FULLSCREENAPP
                emit(ShellEvent::Fullscreen { on: lp.0 != 0 });
            }
        }
        WM_SETTINGCHANGE => {
            let area = if lp.0 != 0 {
                unsafe { PCWSTR(lp.0 as *const u16).to_string() }.unwrap_or_default()
            } else {
                String::new()
            };
            emit(ShellEvent::Setting { action: code, area });
        }
        WM_POWERBROADCAST => {
            match code {
                0xa => emit(ShellEvent::Power),         // PBT_APMPOWERSTATUSCHANGE
                0x12 | 0x7 => emit(ShellEvent::Resume), // PBT_APMRESUMEAUTOMATIC / SUSPEND
                0x8013 if lp.0 != 0 => {
                    // PBT_POWERSETTINGCHANGE: POWERBROADCAST_SETTING.
                    let s = unsafe { &*(lp.0 as *const POWERBROADCAST_SETTING) };
                    let value = if s.DataLength >= 4 {
                        unsafe { std::ptr::read_unaligned(s.Data.as_ptr() as *const u32) }
                    } else {
                        0
                    };
                    if s.PowerSetting == GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS {
                        emit(ShellEvent::Brightness { level: value });
                    } else if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                        emit(ShellEvent::Screen { on: value != 0 });
                    } else {
                        emit(ShellEvent::Power);
                    }
                }
                _ => {}
            }
            return LRESULT(1);
        }
        // WM_DEVICECHANGE, DBT_DEVNODES_CHANGED.
        0x0219 if code == 0x0007 => emit(ShellEvent::DeviceNodes),
        WM_WTSSESSION_CHANGE => {
            if code == 7 || code == 8 {
                emit(ShellEvent::Session { locked: code == 7 }); // WTS_SESSION_LOCK / UNLOCK
            }
        }
        MSG_RECYCLE | MSG_FREESPACE => {
            // SHCNRF_NewDelivery: wParam a shared-memory handle, lParam the process; lock + unlock frees it.
            unsafe {
                let mut pidls: *mut *mut ITEMIDLIST = std::ptr::null_mut();
                let mut event = 0i32;
                let lock = SHChangeNotification_Lock(
                    HANDLE(wp.0 as *mut c_void),
                    lp.0 as u32,
                    Some(&mut pidls),
                    Some(&mut event),
                );
                if !lock.is_invalid() {
                    let _ = SHChangeNotification_Unlock(lock);
                }
            }
            emit(if msg == MSG_RECYCLE {
                ShellEvent::RecycleBin
            } else {
                ShellEvent::FreeSpace
            });
        }
        WM_TIMECHANGE => emit(ShellEvent::Time),
        // Handled before the reply: Windows ends the process once every window has answered.
        WM_ENDSESSION => {
            if code != 0 {
                emit(ShellEvent::SessionEnd);
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => emit(ShellEvent::Display),
        // A second launch handing over its arguments (runtime/instance.rs).
        windows::Win32::UI::WindowsAndMessaging::WM_COPYDATA if lp.0 != 0 => {
            let data = unsafe { &*(lp.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT) };
            if data.dwData == crate::runtime::instance::COPY_ARGS && !data.lpData.is_null() {
                let bytes = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
                let args: Vec<String> = String::from_utf8_lossy(bytes)
                    .split(char::from(0))
                    .filter(|a| !a.is_empty())
                    .map(str::to_string)
                    .collect();
                rt::set_timeout(0, move || crate::runtime::instance::second_instance(args));
            }
            return LRESULT(1);
        }
        // The dock's own tray host broadcasts TaskbarCreated too: only a new Explorer counts.
        m if m == taskbar_created && m != 0 && hook_explorer() => {
            emit(ShellEvent::ExplorerRestarted);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The handle of the IP change registration, released at exit.
static IP_HANDLE: AtomicIsize = AtomicIsize::new(0);
static NETWORK_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn on_address(_: *const c_void, _: *const MIB_UNICASTIPADDRESS_ROW, _: MIB_NOTIFICATION_TYPE) {
    // One per address: a burst is reported once.
    if NETWORK_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    rt::post(|| {
        NETWORK_PENDING.store(false, Ordering::Release);
        emit(ShellEvent::Network);
    });
}

fn change_notify(hwnd: HWND, pidl: *mut ITEMIDLIST, sources: i32, events: i32, message: u32) {
    if pidl.is_null() {
        return;
    }
    let entry = SHChangeNotifyEntry {
        pidl,
        fRecursive: BOOL(1),
    };
    // SHCNRF_NewDelivery (0x8000).
    let sources = windows::Win32::UI::Shell::SHCNRF_SOURCE(sources | 0x8000);
    unsafe {
        let _ = SHChangeNotifyRegister(hwnd, sources, events, message, 1, &entry);
    }
}

/// Starts listening; `sink` sees every event first (main's handler), then the listeners.
pub fn start_shell_events(sink: impl Fn(&ShellEvent) + 'static) {
    if started() {
        return;
    }
    SINK.with(|s| *s.borrow_mut() = Some(Rc::new(sink)));
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(core_proc),
            hInstance: instance.into(),
            lpszClassName: w!("WindowsBarRsShellEvents"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // A top-level window, never shown: broadcasts don't reach message-only windows.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("WindowsBarRsShellEvents"),
            w!("WindowsBar (Rust) shell events"),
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
            elog!("[shell-events] no window");
            return;
        };
        let shellhook = RegisterWindowMessageW(w!("SHELLHOOK"));
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        H.with(|h| {
            let mut h = h.borrow_mut();
            h.core = Some(hwnd);
            h.shellhook = shellhook;
            h.taskbar_created = taskbar_created;
        });
        let _ = RegisterShellHookWindow(hwnd);
        // The dock's own windows included for the foreground: clicking the dock is how a flyout
        // or Start loses the foreground, and follow_foreground needs to see that.
        let mut base = Vec::new();
        if let Some(hk) = hook(
            &[(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND)],
            0,
            0,
            false,
            |_, hwnd, id_object| {
                let hwnd = key(hwnd);
                if id_object != 0 || hwnd == 0 {
                    return;
                }
                follow_moves(hwnd);
                emit(ShellEvent::Foreground { hwnd });
            },
        ) {
            base.push(hk);
        }
        // EVENT_SYSTEM_MINIMIZESTART/END, EVENT_OBJECT_CLOAKED/UNCLOAKED.
        if let Some(hk) = hook(
            &[(0x0016, 0x0017), (0x8017, 0x8018)],
            0,
            0,
            true,
            |_, hwnd, id_object| {
                let hwnd = key(hwnd);
                if id_object == 0 && hwnd != 0 {
                    emit(ShellEvent::WindowState { hwnd });
                }
            },
        ) {
            base.push(hk);
        }
        H.with(|h| h.borrow_mut().started = base);
        // A second AppBar that reserves nothing: Explorer sends every AppBar ABN_FULLSCREENAPP.
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: APPBAR_CALLBACK,
            ..Default::default()
        };
        SHAppBarMessage(ABM_NEW, &mut abd);
        let abd_hwnd = key(hwnd);
        std::mem::forget(crate::services::exit::on_exit(move || {
            let mut abd = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                hWnd: from_key(abd_hwnd),
                ..Default::default()
            };
            SHAppBarMessage(ABM_REMOVE, &mut abd);
            let h = IP_HANDLE.load(Ordering::Acquire);
            if h != 0 {
                let _ = CancelMibChangeNotify2(HANDLE(h as *mut c_void));
            }
            H.with(|h| *h.borrow_mut() = Hooks::default());
        }));
        // Battery, power source, panel brightness, display on/off: current value now, then changes.
        for id in [
            GUID_BATTERY_PERCENTAGE_REMAINING,
            GUID_ACDC_POWER_SOURCE,
            GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS,
            GUID_CONSOLE_DISPLAY_STATE,
        ] {
            let _ = RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &id,
                windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE,
            );
        }
        // Lock and unlock of this session.
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        // The shell's change notifications: each fixed drive's $Recycle.Bin (recycling is a
        // file-system move there), the bin itself (emptying), and free space / drives anywhere.
        let drives = GetLogicalDrives();
        for i in 0..26u32 {
            if drives & (1 << i) == 0 {
                continue;
            }
            let root = format!("{}:\\", (b'A' + i as u8) as char);
            let wide = encode_wide(&root);
            if GetDriveTypeW(pcwstr(&wide)) != 3 {
                continue; // DRIVE_FIXED only
            }
            let bin = encode_wide(&format!("{root}$Recycle.Bin"));
            change_notify(hwnd, ILCreateFromPathW(pcwstr(&bin)), 0x3, 0x2b01f, MSG_RECYCLE);
        }
        if let Ok(pidl) = SHGetSpecialFolderLocation(HWND::default(), 0x000a /* CSIDL_BITBUCKET */) {
            change_notify(hwnd, pidl, 0x2, 0x2b01f, MSG_RECYCLE);
        }
        if let Ok(pidl) = SHGetSpecialFolderLocation(HWND::default(), 0x0000 /* CSIDL_DESKTOP */) {
            change_notify(hwnd, pidl, 0x2, 0x401e0, MSG_FREESPACE);
        }
        // IPv4 address changes (a network came or went).
        let mut handle = HANDLE::default();
        if NotifyUnicastIpAddressChange(AF_INET, Some(on_address), None, BOOLEAN(0), &mut handle).is_ok() {
            IP_HANDLE.store(handle.0 as isize, Ordering::Release);
        }
    }
    hook_explorer();
    follow_moves(foreground());
    sync_watches();
    sync_destroy_hook();
    sync_pointer_hook();
    sync_menu_hook();
    sync_scroll_hook();
}
