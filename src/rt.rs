//! The runtime the TypeScript original got from its JS engine, rebuilt on Win32:
//! - one UI thread running the message loop (everything the original runs on its event loop
//!   runs here, single-threaded, so state needs no locks);
//! - `set_timeout` / `set_interval` / `clear`, fired from one coalesced `SetTimer` on a hidden
//!   message window, so timers keep firing inside modal loops (menus, window moves);
//! - `spawn`: blocking work (network, files, child processes) on a worker pool, its result handed
//!   back to the UI thread, as an awaited promise resumes there;
//! - `post`: any thread queues a closure for the UI thread.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HMENU, HWND_MESSAGE, KillTimer, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER,
    WNDCLASSW,
};
use windows::core::w;

pub type TimerId = u64;

const WM_WAKE: u32 = WM_APP + 1;
const TIMER_EVENT: usize = 1;
const WORKERS: usize = 8;

/// The hidden message window that wakes the UI thread (as an isize: HWND is not Send).
static WAKE_HWND: AtomicIsize = AtomicIsize::new(0);
/// Closures queued for the UI thread by `post`.
static INBOX: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());

enum Kind {
    Once(Option<Box<dyn FnOnce()>>),
    Every(Duration, Rc<RefCell<Box<dyn FnMut()>>>),
}

#[derive(Default)]
struct Timers {
    heap: BinaryHeap<Reverse<(Instant, TimerId)>>,
    live: HashMap<TimerId, Kind>,
    next: TimerId,
    /// The due time SetTimer is armed for, to skip re-arming for the same moment.
    armed: Option<Instant>,
}

/// The UI-thread half of `spawn`: takes the worker's result.
type Callback = Box<dyn FnOnce(Box<dyn Any + Send>)>;

thread_local! {
    static TIMERS: RefCell<Timers> = RefCell::new(Timers { next: 1, ..Default::default() });
    static CALLBACKS: RefCell<HashMap<u64, Callback>> = RefCell::new(HashMap::new());
    static NEXT_CALLBACK: Cell<u64> = const { Cell::new(1) };
    static IS_UI: Cell<bool> = const { Cell::new(false) };
}

fn wake_hwnd() -> Option<HWND> {
    match WAKE_HWND.load(Ordering::Acquire) {
        0 => None,
        v => Some(HWND(v as *mut _)),
    }
}

/// Runs `f`, logging a panic instead of unwinding into the message loop (the original logs a
/// throwing callback and carries on).
pub fn guard<R>(label: &str, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(panic) => {
            let text = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            elog!("[{label}] {text}");
            None
        }
    }
}

/// Creates the message window on the calling thread, which becomes the UI thread (a COM
/// single-threaded apartment, as the shell, WIC and drag & drop need).
pub fn init() {
    IS_UI.with(|u| u.set(true));
    unsafe {
        let _ =
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let instance = GetModuleHandleW(None).expect("GetModuleHandleW");
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("WindowsBarRs.Runtime"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("WindowsBarRs.Runtime"),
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
        .expect("runtime message window");
        WAKE_HWND.store(hwnd.0 as isize, Ordering::Release);
    }
}

/// True on the UI thread (the one that called `init`).
pub fn is_ui_thread() -> bool {
    IS_UI.with(|u| u.get())
}

/// Runs the message loop until `quit`; returns the exit code.
pub fn run() -> i32 {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    msg.wParam.0 as i32
}

/// Ends the message loop; `run` returns `code`.
pub fn quit(code: i32) {
    unsafe { PostQuitMessage(code) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_WAKE => {
            drain_inbox();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_EVENT => {
            TIMERS.with(|t| t.borrow_mut().armed = None);
            fire_due();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---------------------------------------------------------------- post / spawn

/// Queues `f` to run on the UI thread (from any thread).
pub fn post(f: impl FnOnce() + Send + 'static) {
    let was_empty = {
        let mut inbox = INBOX.lock().unwrap_or_else(|e| e.into_inner());
        let empty = inbox.is_empty();
        inbox.push(Box::new(f));
        empty
    };
    // One wake message per batch: the drain takes everything queued by then.
    if was_empty && let Some(hwnd) = wake_hwnd() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

fn drain_inbox() {
    let jobs = std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()));
    for job in jobs {
        guard("post", job);
    }
}

type Job = Box<dyn FnOnce() + Send>;

fn pool() -> &'static mpsc::Sender<Job> {
    static POOL: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..WORKERS {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("worker-{i}"))
                .spawn(move || {
                    // Blocking COM and WinRT work runs here: the multithreaded apartment.
                    unsafe {
                        let _ = windows::Win32::System::Com::CoInitializeEx(
                            None,
                            windows::Win32::System::Com::COINIT_MULTITHREADED,
                        );
                    }
                    loop {
                        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        match job {
                            Ok(job) => {
                                guard("worker", job);
                            }
                            Err(_) => break,
                        }
                    }
                })
                .expect("worker thread");
        }
        tx
    })
}

/// Runs `work` on a worker thread, then `done(result)` on the UI thread: the original's
/// `const result = await somethingAsync(); done(result)`. A panicking `work` is logged and `done`
/// is dropped without running. Call from the UI thread.
pub fn spawn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    debug_assert!(is_ui_thread(), "rt::spawn off the UI thread");
    let id = NEXT_CALLBACK.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    CALLBACKS.with(|c| {
        c.borrow_mut().insert(
            id,
            Box::new(move |value: Box<dyn Any + Send>| {
                if let Ok(value) = value.downcast::<T>() {
                    done(*value);
                }
            }),
        )
    });
    let job: Job = Box::new(move || {
        let result = guard("spawn", work);
        post(move || {
            let callback = CALLBACKS.with(|c| c.borrow_mut().remove(&id));
            if let (Some(callback), Some(value)) = (callback, result) {
                callback(Box::new(value));
            }
        });
    });
    let _ = pool().send(job);
}

/// Fire-and-forget blocking work on the pool (no result for the UI thread).
pub fn spawn_detached(work: impl FnOnce() + Send + 'static) {
    let _ = pool().send(Box::new(work));
}

// ---------------------------------------------------------------- timers

/// `setTimeout(f, ms)`.
pub fn set_timeout(ms: u64, f: impl FnOnce() + 'static) -> TimerId {
    add_timer(Duration::from_millis(ms), Kind::Once(Some(Box::new(f))))
}

/// `setInterval(f, ms)`: first call after `ms`.
pub fn set_interval(ms: u64, f: impl FnMut() + 'static) -> TimerId {
    let period = Duration::from_millis(ms.max(1));
    add_timer(period, Kind::Every(period, Rc::new(RefCell::new(Box::new(f)))))
}

/// `clearTimeout` / `clearInterval` (unknown or finished ids are ignored).
pub fn clear(id: TimerId) {
    TIMERS.with(|t| t.borrow_mut().live.remove(&id));
}

/// Clears an optional timer slot and empties it (`clearTimeout(x); x = undefined`).
pub fn clear_slot(slot: &Cell<Option<TimerId>>) {
    if let Some(id) = slot.take() {
        clear(id);
    }
}

fn add_timer(delay: Duration, kind: Kind) -> TimerId {
    let id = TIMERS.with(|t| {
        let mut t = t.borrow_mut();
        let id = t.next;
        t.next += 1;
        t.heap.push(Reverse((Instant::now() + delay, id)));
        t.live.insert(id, kind);
        id
    });
    arm();
    id
}

enum Fire {
    Once(Box<dyn FnOnce()>),
    Every(Rc<RefCell<Box<dyn FnMut()>>>),
}

/// Runs the timers due now (not ones a callback schedules for now: those wait a turn).
fn fire_due() {
    let now = Instant::now();
    loop {
        let fire = TIMERS.with(|t| {
            let mut t = t.borrow_mut();
            loop {
                let Reverse((due, id)) = *t.heap.peek()?;
                if due > now {
                    return None;
                }
                t.heap.pop();
                match t.live.get_mut(&id) {
                    None => continue, // cleared
                    Some(Kind::Once(f)) => {
                        let f = f.take();
                        t.live.remove(&id);
                        if let Some(f) = f {
                            return Some(Fire::Once(f));
                        }
                    }
                    Some(Kind::Every(period, f)) => {
                        let (period, f) = (*period, f.clone());
                        // Behind schedule (a long callback, sleep): the next call is a period from now.
                        let next = if due + period > now { due + period } else { now + period };
                        t.heap.push(Reverse((next, id)));
                        return Some(Fire::Every(f));
                    }
                }
            }
        });
        match fire {
            None => break,
            Some(Fire::Once(f)) => {
                guard("timer", f);
            }
            Some(Fire::Every(f)) => {
                // A modal loop inside the callback can dispatch this timer again: skip, don't re-enter.
                if let Ok(mut f) = f.try_borrow_mut() {
                    guard("interval", &mut *f);
                }
            }
        }
    }
    arm();
}

/// Points the window timer at the earliest live timer.
fn arm() {
    let Some(hwnd) = wake_hwnd() else { return };
    let next = TIMERS.with(|t| {
        let mut t = t.borrow_mut();
        // Drop cleared timers from the top so they don't wake the thread.
        while let Some(Reverse((_, id))) = t.heap.peek() {
            if t.live.contains_key(id) {
                break;
            }
            t.heap.pop();
        }
        let next = t.heap.peek().map(|Reverse((due, _))| *due);
        if next == t.armed {
            return Err(());
        }
        t.armed = next;
        Ok(next)
    });
    let Ok(next) = next else { return };
    unsafe {
        match next {
            None => {
                let _ = KillTimer(hwnd, TIMER_EVENT);
            }
            Some(due) => {
                // Rounded up: a timer that fires a hair early finds nothing due and costs a re-arm.
                let wait = due.saturating_duration_since(Instant::now());
                let ms = wait.as_micros().div_ceil(1000).clamp(1, 0x7fff_ffff) as u32;
                SetTimer(hwnd, TIMER_EVENT, ms, None);
            }
        }
    }
}
