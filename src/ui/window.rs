//! Native windows painted by the UI engine: what Tarve's `Window` / `createApp` windows were.
//!
//! Each window owns a view function. It is re-run when the window is invalidated (any store
//! change invalidates every window, as Tarve's stores re-render), laid out, and painted with
//! Direct2D into a DirectComposition swap chain, so the window has per-pixel alpha (rounded,
//! translucent docks) and the GPU composes it. Frames are paced by the display: a window renders
//! when its swap chain can take a frame (its frame latency object, see `Latency`), at once if the
//! last frame is on screen, else when it gets there, so the UI thread never waits in `Present` and
//! a busy window renders once a refresh. Transitions run on the same clock.
//!
//! Input follows the DOM: the hovered chain gets `hover` styles and `onHover`; the pressed chain
//! gets `active`; a press and release on the same element is a click. A press on a `draggable`
//! element past 4 px drags it over the window's drop targets (Tarve's pointer drag); files from
//! Explorer reach `onFileDrop` targets through OLE (`file_drop`). A press on a `focusable`
//! element gives it the keyboard; `Scroll` boxes scroll with the wheel and their scrollbar.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1RenderTarget,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIOutput, IDXGISurface,
    IDXGISwapChain1, IDXGISwapChain2,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use super::anim::{Motion, Value, keyframes};
use super::color::Color;
use super::d2d::d2d;
use super::layout::{FNode, Frame, LayoutCache, Rect, apply_scroll, build_kept, hit};
use super::node::{DragMove, DropEvent, El, FileDrop, Handlers, Key, Point, PointerEvent, Tag};
use super::render::{BitmapCache, Painter};
use super::style::{Cursor, Length, Prop, StateStyle, Style, Transform};

const WM_RENDER: u32 = WM_APP + 10;
const WM_FRAME: u32 = WM_APP + 11;
/// The AppBar callback message (ABN_POSCHANGED and friends).
const WM_APPBAR: u32 = WM_APP + 12;
/// Not in the `windows` crate's WindowsAndMessaging module (0.58).
const WM_MOUSELEAVE: u32 = 0x02A3;
const CLASS: PCWSTR = w!("WindowsBarRs.Window");

/// How a window opens.
#[derive(Clone, Debug)]
pub struct WindowOptions {
    pub title: String,
    /// Position and size in physical px (screen coordinates).
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Above normal windows (the dock, its popups).
    pub topmost: bool,
    /// No taskbar button, not in Alt+Tab (WS_EX_TOOLWINDOW).
    pub tool: bool,
    /// Clicks don't take the focus from the app in front (WS_EX_NOACTIVATE).
    pub no_activate: bool,
    pub visible: bool,
    /// What the window clears to before painting (transparent by default).
    pub clear: Color,
    /// A normal, framed top-level window drawn edge to edge: its own title bar (`drag_region`
    /// elements move it), the system's resize borders, corners and shadow, a taskbar button.
    pub custom_frame: bool,
    /// The smallest size the user may drag a `custom_frame` window to (logical px).
    pub min_width: i32,
    pub min_height: i32,
    /// A `custom_frame` window over Windows 11's acrylic backdrop (blurred desktop behind it),
    /// with a dark frame; what it clears to and paints translucently shows the backdrop.
    pub acrylic: bool,
}

impl Default for WindowOptions {
    fn default() -> Self {
        WindowOptions {
            title: String::new(),
            x: 0,
            y: 0,
            width: 200,
            height: 100,
            topmost: false,
            tool: false,
            no_activate: false,
            visible: true,
            clear: Color::TRANSPARENT,
            custom_frame: false,
            min_width: 0,
            min_height: 0,
            acrylic: false,
        }
    }
}

/// A press on a `draggable` element. It stays pending until the pointer travels past
/// `DRAG_THRESHOLD`, so an ordinary click on a draggable still clicks.
struct PointerDrag {
    source: u64,
    /// The source's `id` (what drop targets get as the source).
    id: String,
    /// The source's handlers as last seen (it may re-render or go away during the drag).
    on: Handlers,
    origin: (f32, f32),
    active: bool,
    /// The drop target under the pointer, with its handlers as last seen.
    over: Option<(u64, Handlers)>,
}

const DRAG_THRESHOLD: f32 = 4.0;

/// Files dragged in from the system: their paths and the file drop target under the pointer.
#[derive(Default)]
struct FileDrag {
    paths: Vec<String>,
    over: Option<(u64, Handlers)>,
}

struct Gfx {
    swapchain: IDXGISwapChain1,
    /// The swap chain's frame latency object (None where it could not be made: `Present` then
    /// paces the window, blocking, as before).
    latency: Option<Arc<Latency>>,
    dc: ID2D1DeviceContext,
    rt: ID2D1RenderTarget,
    target: Option<ID2D1Bitmap1>,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

struct WinState {
    hwnd: HWND,
    options: WindowOptions,
    /// Device px per logical px.
    scale: f32,
    /// Client size in physical px.
    size: (u32, u32),
    view: Rc<dyn Fn() -> El>,
    frame: Option<Frame>,
    /// The layout tree kept between frames.
    layout: LayoutCache,
    gfx: Option<Gfx>,
    bitmaps: BitmapCache,
    motion: Motion,
    /// Last pointer position (logical px), while the pointer is over the window.
    pointer: Option<(f32, f32)>,
    /// Identities of the hovered chain.
    hovered: Vec<u64>,
    /// Identities of the chain pressed by the left button, and the element pressed.
    pressed: Vec<u64>,
    /// What the middle button went down on.
    middle: Vec<u64>,
    tracking: bool,
    render_posted: bool,
    /// A render is wanted (data changed, or an animation's next frame) and has not run yet.
    pending: bool,
    /// Since when the frame thread waits for this window's swap chain to take a frame
    /// (`wait_for_frame`).
    waiting: Option<Instant>,
    /// Data changed while the window was hidden: it renders again before it shows.
    stale: bool,
    /// Cloaked by its owner (an auto-hidden dock): nothing it draws can be seen, so it does not
    /// render at all, animations included, until it is resumed.
    suspended: bool,
    sizes: HashMap<u64, (f32, f32)>,
    cursor: Cursor,
    /// The AppBar this window holds: edge, thickness and overlap in logical px.
    appbar: Option<(AppBarEdge, f32, f32)>,
    /// WM_ACTIVATE: activated or not, and the window taking (or giving) the activation.
    on_activate: Option<ActivateHook>,
    /// WM_KEYDOWN while the window has the keyboard: the virtual-key code.
    on_key: Option<Rc<dyn Fn(u32)>>,
    /// WM_DESTROY: the window is gone (closed by the user, Alt+F4, or `close`).
    on_closed: Option<Rc<dyn Fn()>>,
    drag: Option<PointerDrag>,
    file: FileDrag,
    /// The OLE drop target is registered (once a frame had a file drop target).
    drop_registered: bool,
    /// The element with the keyboard focus.
    focused: Option<u64>,
    /// Scroll offsets of the `Scroll` boxes, and how far each can go (by identity).
    scroll: HashMap<u64, f32>,
    scroll_max: HashMap<u64, f32>,
    /// The last left press: when, on what, where (double clicks).
    last_press: Option<(Instant, u64, (f32, f32))>,
}

/// A press in any of this process's windows: the window, and the id of the deepest element with
/// one under the pointer (a popup's light dismiss, for presses that take no activation).
type PressHook = Rc<dyn Fn(HWND, Option<String>)>;
/// WM_ACTIVATE: activated or not, and the other window of the change.
type ActivateHook = Rc<dyn Fn(bool, Option<HWND>)>;

thread_local! {
    static WINDOWS: RefCell<HashMap<isize, Rc<RefCell<WinState>>>> = RefCell::new(HashMap::new());
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
    static PRESS_HOOKS: RefCell<Vec<(u64, PressHook)>> = const { RefCell::new(Vec::new()) };
    static NEXT_HOOK: Cell<u64> = const { Cell::new(0) };
    /// Elements a view lifted to the top of its window (drop-down lists, modals), this render.
    static PORTALS: RefCell<Vec<El>> = const { RefCell::new(Vec::new()) };
    /// The window whose view is running.
    static CURRENT: Cell<Option<isize>> = const { Cell::new(None) };
    /// The window whose pointer callbacks are running.
    static EVENT_WINDOW: Cell<Option<isize>> = const { Cell::new(None) };
    /// Whether a press on a window that takes no activation takes the foreground anyway.
    static PRESS_ACTIVATES: RefCell<Option<Rc<dyn Fn(HWND) -> bool>>> = const { RefCell::new(None) };
    /// A press is taking the foreground (`press_activate`) right now.
    static PRESS_ACTIVATING: Cell<bool> = const { Cell::new(false) };
}

/// Renders the window whose view is running once more at its next frame (when the frame drawn
/// now is on screen): a view that eases something itself, frame by frame.
pub fn request_animation_frame() {
    if let Some(h) = CURRENT.with(Cell::get) {
        request_frame(HWND(h as *mut _));
    }
}

/// Re-renders the window whose pointer event is being handled (a magnifying row following the
/// pointer changes only its own window), or every window outside an event.
pub fn invalidate_event_window() {
    match EVENT_WINDOW.with(Cell::get) {
        Some(h) => post_render(HWND(h as *mut _)),
        None => invalidate_all(),
    }
}

/// `WINDOWSBAR_RS_FRAME_STATS=1`: every 5 s the log gets each window's frames, their average and
/// slowest render (view, layout, paint and present) in ms.
fn frame_stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WINDOWSBAR_RS_FRAME_STATS").is_some())
}

#[derive(Default)]
struct FrameStats {
    since: Option<Instant>,
    /// Title: frames, total ms, slowest ms.
    windows: HashMap<String, (u32, f64, f64)>,
    /// What started the renders: "data" (WM_RENDER) or "frame" (WM_FRAME, an animation).
    causes: HashMap<&'static str, u32>,
    /// Elements drawn mid-animation: their key or id and what moves, frames each.
    animating: HashMap<String, u32>,
}

fn note_cause(cause: &'static str) {
    if frame_stats_on() {
        FRAME_STATS.with(|f| *f.borrow_mut().causes.entry(cause).or_default() += 1);
    }
}

fn note_animating(n: &FNode, nodes: &[FNode], what: String) {
    let name = n.key.clone().or_else(|| n.id.clone()).unwrap_or_else(|| {
        // An unnamed element: its nearest named ancestor, how far up, its tag and width.
        let mut p = n.parent;
        let mut up = 1;
        while let Some(i) = p {
            if let Some(k) = nodes[i].key.clone().or_else(|| nodes[i].id.clone()) {
                return format!("{k}^{up} {:?} w{:.1} #{}", n.tag, n.rect.w, n.ident % 10_000);
            }
            p = nodes[i].parent;
            up += 1;
        }
        format!("{:?} w{:.1} #{}", n.tag, n.rect.w, n.ident % 10_000)
    });
    FRAME_STATS.with(|f| *f.borrow_mut().animating.entry(format!("{name} {what}")).or_default() += 1);
}

thread_local! {
    static FRAME_STATS: RefCell<FrameStats> = RefCell::new(FrameStats::default());
}

fn note_frame(hwnd: HWND, ms: f64) {
    let title = state_of(hwnd)
        .map(|s| s.borrow().options.title.clone())
        .unwrap_or_default();
    FRAME_STATS.with(|f| {
        let mut f = f.borrow_mut();
        let since = *f.since.get_or_insert_with(Instant::now);
        let e = f.windows.entry(title).or_default();
        e.0 += 1;
        e.1 += ms;
        e.2 = e.2.max(ms);
        if since.elapsed().as_secs_f64() >= 5.0 {
            let mut lines: Vec<String> = f
                .windows
                .iter()
                .map(|(t, (n, total, max))| {
                    format!("{t}: {n} frames, avg {:.2} ms, max {max:.2} ms", total / *n as f64)
                })
                .collect();
            lines.sort();
            let mut anim: Vec<(&String, &u32)> = f.animating.iter().collect();
            anim.sort_by(|a, b| b.1.cmp(a.1));
            let anim: Vec<String> = anim.iter().take(6).map(|(k, n)| format!("{k} x{n}")).collect();
            elog!(
                "[frames/5s] {} || causes {:?} || animating {}",
                lines.join(" | "),
                f.causes,
                anim.join(", ")
            );
            *f = FrameStats::default();
        }
    });
}

/// Draws `el` over everything else of the window whose view is running (Tarve's portal): it is
/// laid out as the root's last child, so `absolute` boxes in it are placed in window coordinates
/// and no clipping or scrolling box around the caller cuts it off.
pub fn portal(el: El) {
    PORTALS.with(|p| p.borrow_mut().push(el));
}

/// Runs a view function and lays the elements it lifted (`portal`) over its root; None when the
/// view panicked.
pub fn run_view(view: &dyn Fn() -> El) -> Option<El> {
    PORTALS.with(|p| p.borrow_mut().clear());
    let root = crate::rt::guard("view", view);
    let portals = PORTALS.with(|p| std::mem::take(&mut *p.borrow_mut()));
    let mut root = root?;
    root.children.extend(portals);
    Some(root)
}

/// The window whose view is running (during a render).
pub fn current() -> Option<Window> {
    CURRENT.with(Cell::get).map(|h| Window {
        hwnd: HWND(h as *mut _),
    })
}

/// The box of element `id` in the last frame of the window whose view is running.
pub fn current_rect_of(id: &str) -> Option<Rect> {
    current()?.rect_of(id)
}

/// The size (logical px) of the window whose view is running.
pub fn current_size() -> Option<(f32, f32)> {
    let w = current()?;
    let state = state_of(w.hwnd)?;
    let s = state.try_borrow().ok()?;
    Some((s.size.0 as f32 / s.scale, s.size.1 as f32 / s.scale))
}

/// Calls `f` on every left or right press in any window of the dock, before the press is handled.
pub fn on_any_press(f: impl Fn(HWND, Option<String>) + 'static) -> crate::util::Unsub {
    let id = NEXT_HOOK.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    PRESS_HOOKS.with(|h| h.borrow_mut().push((id, Rc::new(f))));
    Box::new(move || PRESS_HOOKS.with(|h| h.borrow_mut().retain(|(i, _)| *i != id)))
}

/// A left or right press on a window that takes no activation (`no_activate`) takes the
/// foreground anyway when `f(window)` says so, before the press is handled. Over a full-screen
/// app (a game) the dock does as Explorer's taskbar does there: otherwise the popup holding the
/// foreground (the Start menu) closes on the press, Windows hands the foreground back to the app,
/// and the app comes up over the dock and gets the button's release.
pub fn set_press_activates(f: impl Fn(HWND) -> bool + 'static) {
    PRESS_ACTIVATES.with(|p| *p.borrow_mut() = Some(Rc::new(f)));
}

fn press_activate(hwnd: HWND) {
    let Some(f) = PRESS_ACTIVATES.with(|p| p.borrow().clone()) else {
        return;
    };
    if unsafe { GetForegroundWindow() } != hwnd && f(hwnd) {
        PRESS_ACTIVATING.with(|a| a.set(true));
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
        PRESS_ACTIVATING.with(|a| a.set(false));
    }
}

fn state_of(hwnd: HWND) -> Option<Rc<RefCell<WinState>>> {
    WINDOWS.with(|w| w.borrow().get(&(hwnd.0 as isize)).cloned())
}

/// A window handle; cheap to clone. The window lives until `close` (or WM_CLOSE, except a
/// `no_activate` window).
#[derive(Clone)]
pub struct Window {
    hwnd: HWND,
}

impl Window {
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_open(&self) -> bool {
        state_of(self.hwnd).is_some()
    }

    /// Device px per logical px.
    pub fn scale(&self) -> f32 {
        state_of(self.hwnd).map_or(1.0, |s| s.borrow().scale)
    }

    /// Moves and sizes the window (physical px).
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND::default(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Brings the window to the front with the keyboard focus.
    pub fn activate(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// Whether the window is the foreground window.
    pub fn is_focused(&self) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    /// Called on WM_ACTIVATE: activated or not, and the other window of the change.
    pub fn on_activate(&self, f: impl Fn(bool, Option<HWND>) + 'static) {
        if let Some(state) = state_of(self.hwnd) {
            state.borrow_mut().on_activate = Some(Rc::new(f));
        }
    }

    /// Called on WM_KEYDOWN with the virtual-key code.
    pub fn on_key(&self, f: impl Fn(u32) + 'static) {
        if let Some(state) = state_of(self.hwnd) {
            state.borrow_mut().on_key = Some(Rc::new(f));
        }
    }

    /// Called once the window is gone (closed by the user, Alt+F4, or `close`).
    pub fn on_closed(&self, f: impl Fn() + 'static) {
        if let Some(state) = state_of(self.hwnd) {
            state.borrow_mut().on_closed = Some(Rc::new(f));
        }
    }

    pub fn minimize(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
        }
    }

    pub fn is_maximized(&self) -> bool {
        unsafe { IsZoomed(self.hwnd).as_bool() }
    }

    /// Maximizes the window, or restores it when it is maximized.
    pub fn toggle_maximize(&self) {
        let max = self.is_maximized();
        unsafe {
            let _ = ShowWindow(self.hwnd, if max { SW_RESTORE } else { SW_MAXIMIZE });
        }
    }

    /// Shows the window (restored when minimized) and brings it to the front with the keyboard.
    pub fn show_and_activate(&self) {
        refresh_if_stale(self.hwnd);
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// The pointer drag in progress in this window, if one has started (past the threshold).
    pub fn dragging(&self) -> bool {
        state_of(self.hwnd).is_some_and(|s| s.borrow().drag.as_ref().is_some_and(|d| d.active))
    }

    /// Stops all rendering while the window is cloaked (`true`), and renders what changed
    /// meanwhile at once when it comes back (`false`).
    pub fn set_suspended(&self, suspended: bool) {
        let Some(state) = state_of(self.hwnd) else { return };
        let resume = {
            let mut s = state.borrow_mut();
            let was = std::mem::replace(&mut s.suspended, suspended);
            was && !suspended && std::mem::take(&mut s.stale)
        };
        if resume {
            render(self.hwnd);
        }
    }

    pub fn show(&self, visible: bool) {
        if visible {
            refresh_if_stale(self.hwnd);
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
            // Shown without activation it keeps its old place in the z-order, which may be under an
            // always-on-top window that came up since (a game): a popup goes above it.
            if visible && GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 {
                let _ = SetWindowPos(
                    self.hwnd,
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

    pub fn close(&self) {
        self.app_bar(None);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    /// Re-runs the view and repaints (coalesced: once per message-loop turn).
    pub fn invalidate(&self) {
        post_render(self.hwnd);
    }

    /// The box of the element with `id` in the last frame (logical px, window coordinates).
    /// The window's monitor: bounds, work area (physical px) and its scale.
    pub fn screen(&self) -> Screen {
        screen_of(self.hwnd)
    }

    /// Reserves a strip of the screen edge as an AppBar (`size` logical px thick), the window
    /// covering it and reaching `overlap` px over the app beside it; `None` gives the strip back.
    /// Only a new edge, thickness or overlap docks again (every ABM_SETPOS moves windows).
    pub fn app_bar(&self, bar: Option<(AppBarEdge, f32, f32)>) {
        let Some(state) = state_of(self.hwnd) else { return };
        let before = std::mem::replace(&mut state.borrow_mut().appbar, bar);
        let mut abd = appbar_data(self.hwnd);
        unsafe {
            match (before, bar) {
                (_, None) => {
                    if before.is_some() {
                        windows::Win32::UI::Shell::SHAppBarMessage(windows::Win32::UI::Shell::ABM_REMOVE, &mut abd);
                    }
                }
                (b, Some((edge, size, overlap))) => {
                    if b.is_none() {
                        app_bar_call(windows::Win32::UI::Shell::ABM_NEW, &mut abd);
                    }
                    place_app_bar(self.hwnd, edge, size, overlap);
                }
            }
        }
    }

    pub fn rect_of(&self, id: &str) -> Option<Rect> {
        let state = state_of(self.hwnd)?;
        let s = state.try_borrow().ok()?;
        s.frame.as_ref()?.find_id(id).map(|n| n.rect)
    }

    /// The first of `ids` whose element holds the window point (logical px), in the last frame.
    pub fn node_at(&self, ids: &[&str], x: f32, y: f32) -> Option<String> {
        ids.iter()
            .find(|id| self.rect_of(id).is_some_and(|b| b.contains(x, y)))
            .map(|s| s.to_string())
    }

    /// Paints now (for tests and screenshots).
    pub fn render_now(&self) {
        render(self.hwnd);
    }

    /// Tests: the pointer at (`x`, `y`) logical px without moving the real cursor (no leave tracking).
    #[cfg(debug_assertions)]
    pub fn simulate_pointer(&self, x: f32, y: f32) {
        if let Some(state) = state_of(self.hwnd) {
            let mut s = state.borrow_mut();
            s.pointer = Some((x, y));
            s.tracking = true;
        }
        pointer_moved(self.hwnd);
    }

    /// Tests: the centre of the element keyed `counter` in the last frame.
    #[cfg(debug_assertions)]
    pub fn rect_of_key_center(&self) -> Option<(f32, f32)> {
        let state = state_of(self.hwnd)?;
        let s = state.borrow();
        let n = s
            .frame
            .as_ref()?
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("counter"))?;
        Some(n.rect.center())
    }

    /// Tests: a left click at the simulated pointer.
    #[cfg(debug_assertions)]
    pub fn simulate_click(&self) {
        button(self.hwnd, true, false);
        button(self.hwnd, false, false);
    }

    /// Tests: a right click at the simulated pointer.
    #[cfg(debug_assertions)]
    pub fn simulate_context_menu(&self) {
        button(self.hwnd, true, true);
        button(self.hwnd, false, true);
    }

    /// Tests: the left button pressed (or released) at the simulated pointer.
    #[cfg(debug_assertions)]
    pub fn simulate_button(&self, down: bool) {
        button(self.hwnd, down, false);
    }

    /// Tests: a key pressed while the window has the keyboard.
    #[cfg(debug_assertions)]
    pub fn simulate_key(&self, vk: u32) {
        key_down(self.hwnd, vk);
    }

    /// Tests: a typed character.
    #[cfg(debug_assertions)]
    pub fn simulate_char(&self, c: char) {
        char_input(self.hwnd, c);
    }

    /// Tests: the wheel turned by `notches` at the simulated pointer.
    #[cfg(debug_assertions)]
    pub fn simulate_wheel(&self, notches: f32) {
        wheel(self.hwnd, notches);
    }
}

/// A screen edge, for AppBars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppBarEdge {
    Left,
    Top,
    Right,
    Bottom,
}

/// A monitor as a window sees it (physical px).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub work: crate::native::win32::Rect,
    pub scale: f32,
}

pub fn screen_of(hwnd: HWND) -> Screen {
    let (m, work) = crate::native::win32::monitor_of(hwnd);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    Screen {
        x: m.left,
        y: m.top,
        width: m.width(),
        height: m.height(),
        work,
        scale: dpi as f32 / 96.0,
    }
}

fn appbar_data(hwnd: HWND) -> windows::Win32::UI::Shell::APPBARDATA {
    windows::Win32::UI::Shell::APPBARDATA {
        cbSize: size_of::<windows::Win32::UI::Shell::APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: WM_APPBAR,
        ..Default::default()
    }
}

/// SHAppBarMessage through the route the tray host installs (it reaches Explorer's taskbar past
/// the dock's own Shell_TrayWnd).
fn app_bar_call(message: u32, abd: &mut windows::Win32::UI::Shell::APPBARDATA) -> usize {
    let data = *abd;
    let mut copy = data;
    let mut call = || unsafe { windows::Win32::UI::Shell::SHAppBarMessage(message, &mut copy) };
    let r = crate::native::win32::route_app_bar(&mut call);
    *abd = copy;
    r
}

/// ABM_QUERYPOS / ABM_SETPOS for the strip, then the window over it (and `overlap` beyond it),
/// without touching its z-order.
fn place_app_bar(hwnd: HWND, edge: AppBarEdge, size: f32, overlap: f32) {
    use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_QUERYPOS, ABM_SETPOS};
    let screen = screen_of(hwnd);
    let thick = (size * screen.scale).round() as i32;
    let over = (overlap * screen.scale).round() as i32;
    let mut abd = appbar_data(hwnd);
    abd.uEdge = match edge {
        AppBarEdge::Left => ABE_LEFT,
        AppBarEdge::Top => ABE_TOP,
        AppBarEdge::Right => ABE_RIGHT,
        AppBarEdge::Bottom => ABE_BOTTOM,
    };
    let (x0, y0, x1, y1) = (screen.x, screen.y, screen.x + screen.width, screen.y + screen.height);
    abd.rc = RECT {
        left: x0,
        top: y0,
        right: x1,
        bottom: y1,
    };
    let fit = |rc: &mut RECT| match edge {
        AppBarEdge::Bottom => rc.top = rc.bottom - thick,
        AppBarEdge::Top => rc.bottom = rc.top + thick,
        AppBarEdge::Left => rc.right = rc.left + thick,
        AppBarEdge::Right => rc.left = rc.right - thick,
    };
    fit(&mut abd.rc);
    app_bar_call(ABM_QUERYPOS, &mut abd);
    fit(&mut abd.rc);
    app_bar_call(ABM_SETPOS, &mut abd);
    let mut r = abd.rc;
    match edge {
        AppBarEdge::Bottom => r.top -= over,
        AppBarEdge::Top => r.bottom += over,
        AppBarEdge::Left => r.right += over,
        AppBarEdge::Right => r.left -= over,
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Destroys every window (their graphics go with them), before the process exits.
pub fn close_all() {
    let hwnds: Vec<isize> = WINDOWS.with(|w| w.borrow().keys().copied().collect());
    for h in hwnds {
        Window {
            hwnd: HWND(h as *mut _),
        }
        .close();
    }
    WINDOWS.with(|w| w.borrow_mut().clear());
}

thread_local! {
    /// How many times `invalidate_all` ran (`--dock-bench` counts them).
    static INVALIDATIONS: Cell<u64> = const { Cell::new(0) };
}

/// How many times every window was asked to render again so far (`--dock-bench`).
pub fn invalidations() -> u64 {
    INVALIDATIONS.with(Cell::get)
}

/// Every open window re-runs its view: what a store change does.
pub fn invalidate_all() {
    INVALIDATIONS.with(|n| n.set(n.get() + 1));
    let hwnds: Vec<isize> = WINDOWS.with(|w| w.borrow().keys().copied().collect());
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        // A hidden window (a menu, preview or tip not open) renders when it shows, not on every
        // change of data it does not show now. An explicit invalidate() or render_now() still runs.
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            post_render(hwnd);
        } else if let Some(state) = state_of(hwnd) {
            state.borrow_mut().stale = true;
        }
    }
}

/// Renders a hidden window whose data changed before it shows, so it never appears out of date.
fn refresh_if_stale(hwnd: HWND) {
    let stale = state_of(hwnd).is_some_and(|s| std::mem::take(&mut s.borrow_mut().stale));
    if stale {
        render(hwnd);
    }
}

fn post_render(hwnd: HWND) {
    let Some(state) = state_of(hwnd) else { return };
    let mut s = state.borrow_mut();
    if !s.render_posted {
        s.render_posted = true;
        unsafe {
            let _ = PostMessageW(hwnd, WM_RENDER, WPARAM(0), LPARAM(0));
        }
    }
}

fn register_class() {
    if REGISTERED.with(|r| r.replace(true)) {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    }
}

/// Opens a window showing `view()`.
pub fn open(options: WindowOptions, view: impl Fn() -> El + 'static) -> Result<Window> {
    register_class();
    let mut ex = WS_EX_NOREDIRECTIONBITMAP;
    if options.custom_frame {
        ex |= WS_EX_APPWINDOW;
    }
    if options.topmost {
        ex |= WS_EX_TOPMOST;
    }
    if options.tool {
        ex |= WS_EX_TOOLWINDOW;
    }
    if options.no_activate {
        ex |= WS_EX_NOACTIVATE;
    }
    let title = HSTRING::from(options.title.as_str());
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).unwrap_or(HMODULE::default());
        CreateWindowExW(
            ex,
            CLASS,
            &title,
            if options.custom_frame && options.acrylic {
                // Over a backdrop the frame reaches into the whole client area, where DWM would
                // draw its own caption buttons behind ours; without a system menu it draws none.
                WS_OVERLAPPEDWINDOW & !WS_SYSMENU
            } else if options.custom_frame {
                WS_OVERLAPPEDWINDOW
            } else {
                WS_POPUP
            },
            options.x,
            options.y,
            options.width,
            options.height,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )?
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let state = WinState {
        hwnd,
        scale: dpi as f32 / 96.0,
        size: (options.width.max(1) as u32, options.height.max(1) as u32),
        options: options.clone(),
        view: Rc::new(view),
        frame: None,
        layout: LayoutCache::default(),
        gfx: None,
        bitmaps: BitmapCache::default(),
        motion: Motion::default(),
        pointer: None,
        hovered: Vec::new(),
        pressed: Vec::new(),
        middle: Vec::new(),
        tracking: false,
        render_posted: false,
        pending: false,
        waiting: None,
        stale: false,
        suspended: false,
        sizes: HashMap::new(),
        cursor: Cursor::Default,
        appbar: None,
        on_activate: None,
        on_key: None,
        on_closed: None,
        drag: None,
        file: FileDrag::default(),
        drop_registered: false,
        focused: None,
        scroll: HashMap::new(),
        scroll_max: HashMap::new(),
        last_press: None,
    };
    WINDOWS.with(|w| w.borrow_mut().insert(hwnd.0 as isize, Rc::new(RefCell::new(state))));
    if options.custom_frame {
        unsafe {
            // Windows 11's rounded corners; the frame is recalculated by our WM_NCCALCSIZE now
            // that the window's state exists (the client area takes the whole window).
            let round: i32 = 2; // DWMWCP_ROUND
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
                &round as *const i32 as *const _,
                4,
            );
            if options.acrylic {
                use windows::Win32::Graphics::Dwm::{
                    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                    DwmExtendFrameIntoClientArea,
                };
                use windows::Win32::UI::Controls::MARGINS;
                let dark: i32 = 1;
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &dark as *const i32 as *const _,
                    4,
                );
                // The backdrop shows through the whole client area (frame extended into all of it).
                let all = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &all);
                let backdrop = DWMSBT_TRANSIENTWINDOW;
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    &backdrop as *const _ as *const _,
                    4,
                );
            }
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok()
                && let Some(state) = state_of(hwnd)
            {
                state.borrow_mut().size = ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32);
            }
        }
    }
    render(hwnd);
    if options.visible {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    Ok(Window { hwnd })
}

fn create_gfx(hwnd: HWND, size: (u32, u32), scale: f32) -> Result<Gfx> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let hw = D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        );
        if hw.is_err() {
            // No usable GPU (remote session, broken driver): the software rasterizer.
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        let device = device.expect("D3D11 device");
        let dxgi: IDXGIDevice = device.cast()?;
        // At most one frame waiting for the screen (the default lets three queue, up to three
        // refreshes between a pointer move and its picture).
        if let Ok(d1) = device.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice1>() {
            let _ = d1.SetMaximumFrameLatency(1);
        }
        let adapter = dxgi.GetAdapter()?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let mut desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0.max(1),
            Height: size.1.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
            ..Default::default()
        };
        // With a frame latency object the window renders when the swap chain can take a frame
        // instead of blocking in Present; without one (it could not be made) Present paces it.
        let waitable = factory
            .CreateSwapChainForComposition(&device, &desc, None::<&IDXGIOutput>)
            .ok()
            .and_then(|sc| Latency::of(&sc).map(|l| (sc, l)));
        let (swapchain, latency) = match waitable {
            Some((sc, l)) => (sc, Some(l)),
            None => {
                desc.Flags = 0;
                (
                    factory.CreateSwapChainForComposition(&device, &desc, None::<&IDXGIOutput>)?,
                    None,
                )
            }
        };
        let d2d_device = d2d().CreateDevice(&dxgi)?;
        let dc = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&swapchain)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;
        let rt: ID2D1RenderTarget = dc.cast()?;
        let mut gfx = Gfx {
            swapchain,
            latency,
            dc,
            rt,
            target: None,
            _dcomp: dcomp,
            _target: target,
            _visual: visual,
        };
        attach_target(&mut gfx, scale)?;
        Ok(gfx)
    }
}

/// Points the device context at the swap chain's back buffer.
fn attach_target(gfx: &mut Gfx, scale: f32) -> Result<()> {
    unsafe {
        let surface: IDXGISurface = gfx.swapchain.GetBuffer(0)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: ManuallyDrop::new(None),
        };
        let bitmap = gfx.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
        gfx.dc.SetTarget(&bitmap);
        gfx.dc.SetDpi(96.0 * scale, 96.0 * scale);
        gfx.target = Some(bitmap);
        Ok(())
    }
}

fn resize_gfx(gfx: &mut Gfx, size: (u32, u32), scale: f32) -> Result<()> {
    unsafe {
        gfx.dc.SetTarget(None);
        gfx.target = None;
        // The flags the swap chain was made with.
        let flags = if gfx.latency.is_some() {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        } else {
            DXGI_SWAP_CHAIN_FLAG(0)
        };
        gfx.swapchain
            .ResizeBuffers(2, size.0.max(1), size.1.max(1), DXGI_FORMAT_B8G8R8A8_UNORM, flags)?;
    }
    attach_target(gfx, scale)
}

/// The paint of node `n` now: its style, with `active` over `focus` over `hover` over
/// `groupHover` when they apply, each property through its transition (from its `motionFrom`
/// value when it first appears), then its keyframe animation.
fn paint_now(
    n: &FNode,
    nodes: &[FNode],
    hovered: &HashSet<u64>,
    pressed: &HashSet<u64>,
    focused: Option<u64>,
    motion: &mut Motion,
    now: Instant,
) -> StateStyle {
    let s = &n.style;
    let mut state = StateStyle::default();
    if let Some(g) = &s.group_hover {
        let mut p = n.parent;
        while let Some(i) = p {
            if nodes[i].style.group == Some(true) && hovered.contains(&nodes[i].ident) {
                state.merge(g);
                break;
            }
            p = nodes[i].parent;
        }
    }
    if let Some(h) = &s.hover
        && hovered.contains(&n.ident)
    {
        state.merge(h);
    }
    if let Some(f) = &s.focus
        && focused == Some(n.ident)
    {
        state.merge(f);
    }
    if let Some(a) = &s.active
        && pressed.contains(&n.ident)
    {
        state.merge(a);
    }
    let mut p = s.paint_with(Some(&state));
    let id = n.ident;
    let tr = |prop| s.transition_for(prop);
    if let Some(c) = p
        .background
        .or((!s.transition.is_empty()).then_some(Color::TRANSPARENT))
    {
        p.background = motion
            .value(id, Prop::Background, Value::Color(c), tr(Prop::Background), now)
            .color();
    }
    if let Some(c) = p.border_color {
        p.border_color = motion
            .value(id, Prop::BorderColor, Value::Color(c), tr(Prop::BorderColor), now)
            .color();
    }
    if let Some(c) = p.foreground {
        p.foreground = motion
            .value(id, Prop::Foreground, Value::Color(c), tr(Prop::Foreground), now)
            .color();
    }
    let from = n.motion_from.as_deref();
    let opacity = p.opacity.unwrap_or(1.0);
    p.opacity = motion
        .value_from(
            id,
            Prop::Opacity,
            Value::Num(opacity),
            tr(Prop::Opacity),
            now,
            from.and_then(|m| m.opacity).map(Value::Num),
        )
        .num();
    let t = p.transform.unwrap_or(Transform::IDENTITY);
    p.transform = motion
        .value_from(
            id,
            Prop::Transform,
            Value::Transform(t),
            tr(Prop::Transform),
            now,
            from.and_then(|m| m.transform).map(Value::Transform),
        )
        .transform();
    if let Some(a) = &s.animation
        && let Some(t) = motion.animate(id, a, now)
    {
        keyframes(&mut p, a, t);
        if frame_stats_on() {
            note_animating(n, nodes, "keyframes".into());
        }
    }
    if frame_stats_on() {
        let running = motion.running_props(id);
        if !running.is_empty() {
            note_animating(n, nodes, format!("{running:?}"));
        }
    }
    p
}

/// How a render waits for its window's swap chain to take a frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// Now if the swap chain takes a frame, else when it does: the frame thread wakes the window
    /// (data changed, the pointer moved, an animation's next frame).
    Next,
    /// Now, after waiting up to `FRAME_WAIT_MS` for the swap chain: the caller wants the picture
    /// before it goes on (a resize, a click, a window coming back).
    Now,
    /// Now, ready or not: the swap chain was waited for long enough.
    Late,
}

/// How long a `Pace::Now` render waits for the swap chain (a frame at 30 Hz, and some).
const FRAME_WAIT_MS: u32 = 40;

fn render(hwnd: HWND) {
    render_paced(hwnd, Pace::Now);
}

fn render_paced(hwnd: HWND, pace: Pace) {
    let started = frame_stats_on().then(Instant::now);
    let drawn = render_frame(hwnd, pace);
    if let Some(t) = started.filter(|_| drawn) {
        note_frame(hwnd, t.elapsed().as_secs_f64() * 1000.0);
    }
}

/// One frame of the window; false when it drew nothing (suspended, gone, or waiting for its
/// swap chain).
fn render_frame(hwnd: HWND, pace: Pace) -> bool {
    let Some(state) = state_of(hwnd) else { return false };
    let (view, token) = {
        let mut s = state.borrow_mut();
        if s.suspended {
            s.render_posted = false;
            s.stale = true;
            return false;
        }
        s.render_posted = false;
        // The swap chain's frame, taken before anything is built for it. A render whose caller
        // needs it now (`Now`, after its wait) or that waited long enough (`Late`) goes ahead
        // without one: `Latency::owe` then keeps the count right.
        let latency = s.gfx.as_ref().and_then(|g| g.latency.clone());
        let taken = match (&latency, pace) {
            (None, _) => true,
            (Some(l), Pace::Next) => l.take(0),
            (Some(l), Pace::Now) => l.take(FRAME_WAIT_MS),
            (Some(l), Pace::Late) => l.take(0),
        };
        if !taken && pace == Pace::Next {
            drop(s);
            wait_for_frame(hwnd);
            return false;
        }
        s.stale = false;
        s.pending = false;
        (s.view.clone(), latency.map(|l| (l, taken)))
    };
    // The view runs with no window borrowed: it may read stores or call window functions.
    CURRENT.with(|c| c.set(Some(hwnd.0 as isize)));
    let root = run_view(&*view);
    CURRENT.with(|c| c.set(None));
    let Some(root) = root else {
        // Nothing presented: a frame taken stays for the next render.
        if let Some((l, true)) = token {
            l.give_back();
        }
        return false;
    };
    let mut deferred: Vec<Box<dyn FnOnce()>> = Vec::new();
    let animating;
    {
        let mut guard = state.borrow_mut();
        let s = &mut *guard;
        let now = Instant::now();
        let (lw, lh) = (s.size.0 as f32 / s.scale, s.size.1 as f32 / s.scale);
        s.motion.begin();
        let motion = &mut s.motion;
        let mut frame = build_kept(root, lw, lh, &mut |n| layout_motion(n, motion, now), &mut s.layout);
        // Scroll boxes: content moved by their offsets, and their scrollbars.
        let scrolled = apply_scroll(&mut frame, &s.scroll);
        s.scroll.clear();
        s.scroll_max.clear();
        for &(ident, off, max) in &scrolled {
            s.scroll.insert(ident, off);
            s.scroll_max.insert(ident, max);
        }
        add_scrollbars(hwnd, &mut frame, &scrolled);
        // Gone elements lose the focus; files can come in once a frame has a target for them.
        if let Some(f) = s.focused
            && !frame.nodes.iter().any(|n| n.ident == f)
        {
            s.focused = None;
        }
        if !s.drop_registered && frame.nodes.iter().any(|n| n.on.file_drop_target) {
            s.drop_registered = true;
            deferred.push(Box::new(move || super::file_drop::register(hwnd)));
        }
        // onSize, after the frame is in place.
        let mut seen = HashMap::new();
        for n in &frame.nodes {
            if let Some(cb) = &n.on.size {
                let size = (n.rect.w, n.rect.h);
                seen.insert(n.ident, size);
                if s.sizes.get(&n.ident) != Some(&size) {
                    let cb = cb.clone();
                    deferred.push(Box::new(move || cb(size.0, size.1)));
                }
            }
        }
        s.sizes = seen;
        if s.gfx.is_none() {
            match create_gfx(hwnd, s.size, s.scale) {
                Ok(g) => {
                    // A new swap chain takes its first frame at once: this one.
                    if let Some(l) = &g.latency {
                        l.take(0);
                    }
                    s.gfx = Some(g)
                }
                Err(error) => {
                    elog!("[window] graphics: {error}");
                    s.frame = Some(frame);
                    return false;
                }
            }
        }
        let hovered: HashSet<u64> = s.hovered.iter().copied().collect();
        let pressed: HashSet<u64> = s.pressed.iter().copied().collect();
        let focused = s.focused;
        let clear = s.options.clear;
        let motion = RefCell::new(std::mem::take(&mut s.motion));
        let result = {
            let gfx = s.gfx.as_ref().expect("graphics");
            unsafe {
                gfx.dc.BeginDraw();
                gfx.dc.Clear(Some(&clear.d2d()));
            }
            let painted = Painter::new(&gfx.rt, &mut s.bitmaps).and_then(|mut p| {
                p.paint(&frame, &|_, n| {
                    paint_now(
                        n,
                        &frame.nodes,
                        &hovered,
                        &pressed,
                        focused,
                        &mut motion.borrow_mut(),
                        now,
                    )
                })
            });
            let ended = unsafe { gfx.dc.EndDraw(None, None) };
            let presented = painted
                .and(ended)
                .and_then(|_| unsafe { gfx.swapchain.Present(1, DXGI_PRESENT(0)).ok() });
            // Presented without a frame of its own: the swap chain hands back one count too many.
            if presented.is_ok()
                && let Some((l, false)) = &token
                && gfx.latency.as_ref().is_some_and(|g| Arc::ptr_eq(g, l))
            {
                l.owe();
            }
            presented
        };
        s.motion = motion.into_inner();
        animating = s.motion.end();
        // onTransitionEnd of the transitions that reached their target in this frame.
        for (ident, prop) in s.motion.take_finished() {
            if let Some(cb) = frame
                .nodes
                .iter()
                .find(|n| n.ident == ident)
                .and_then(|n| n.on.transition_end.clone())
            {
                deferred.push(Box::new(move || cb(prop)));
            }
        }
        if let Err(error) = result {
            // Device lost (driver update, GPU reset): rebuild on the next frame.
            elog!("[window] paint: {error}");
            s.gfx = None;
            s.waiting = None;
            s.bitmaps.clear();
            deferred.push(Box::new(move || post_render(hwnd)));
        }
        // Elements may have moved under a still pointer: hover follows the new frame.
        let new_hover = s.pointer.map(|(x, y)| {
            hit(&frame, x, y)
                .iter()
                .map(|&i| frame.nodes[i].ident)
                .collect::<Vec<_>>()
        });
        s.frame = Some(frame);
        if let Some(h) = new_hover
            && h != s.hovered
        {
            deferred.push(Box::new(move || pointer_moved(hwnd)));
        }
    }
    if animating {
        request_frame(hwnd);
    }
    for f in deferred {
        crate::rt::guard("window", f);
    }
    true
}

/// Transitioning layout values (width, height, insets) for the layout pass.
fn layout_motion(n: &mut FNode, motion: &mut Motion, now: Instant) {
    if n.style.transition.is_empty() {
        return;
    }
    let id = n.ident;
    let style = &mut n.style;
    type Field = fn(&mut super::style::Style) -> &mut Option<Length>;
    let pairs: [(Prop, Field); 6] = [
        (Prop::Width, |s| &mut s.width),
        (Prop::Height, |s| &mut s.height),
        (Prop::Top, |s| &mut s.top),
        (Prop::Right, |s| &mut s.right),
        (Prop::Bottom, |s| &mut s.bottom),
        (Prop::Left, |s| &mut s.left),
    ];
    let from = n.motion_from.as_deref();
    for (prop, field) in pairs {
        let t = style.transition_for(prop);
        if let Some(Length::Px(v)) = *field(style) {
            let start = from.and_then(|m| m.of(prop)).map(Value::Num);
            let shown = motion
                .value_from(id, prop, Value::Num(v), t, now, start)
                .num()
                .unwrap_or(v);
            *field(style) = Some(Length::Px(shown));
        }
    }
}

/// Lane of a scroll box's scrollbar (logical px), and its thumb's thickness.
const SCROLLBAR_LANE: f32 = 12.0;
const SCROLLBAR_THUMB: f32 = 6.0;

/// A node made by the window itself (scrollbars), appended to the frame under `parent`.
fn synthetic(frame: &mut Frame, parent: usize, ident: u64, rect: Rect, style: Style, on: Handlers) -> usize {
    let at = frame.nodes.len();
    frame.nodes.push(FNode {
        tag: Tag::View,
        style,
        content: super::node::Content::None,
        on,
        key: None,
        id: None,
        ident,
        parent: Some(parent),
        children: Vec::new(),
        text: None,
        fg: Color::WHITE,
        cursor: Cursor::Default,
        pointer_none: false,
        rect,
        padding: [0.0; 4],
        border: [0.0; 4],
        motion_from: None,
    });
    frame.nodes[parent].children.push(at);
    at
}

/// The overlay scrollbar of every scroll box whose content is taller than it, as Windows 11
/// draws them: a thin rounded thumb at the right edge, which a press or drag moves.
fn add_scrollbars(hwnd: HWND, frame: &mut Frame, scrolled: &[(u64, f32, f32)]) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    for &(ident, off, max) in scrolled {
        if max <= 0.0 {
            continue;
        }
        let Some(i) = frame.nodes.iter().position(|n| n.ident == ident) else {
            continue;
        };
        let b = frame.nodes[i].rect;
        let extent = b.h + max;
        let thumb_h = (b.h * b.h / extent).max(24.0).min(b.h);
        let thumb_y = b.y + (b.h - thumb_h) * (off / max);
        let id = |tag: &str| {
            let mut h = DefaultHasher::new();
            (ident, tag).hash(&mut h);
            h.finish()
        };
        let on = Handlers {
            drag: Some(Rc::new(move |e: PointerEvent| {
                let travel = (e.height - thumb_h).max(1.0);
                let r = ((e.local_y - thumb_h / 2.0) / travel).clamp(0.0, 1.0);
                scroll_to(hwnd, ident, r * max);
            })),
            ..Handlers::default()
        };
        let lane = Rect {
            x: b.x + b.w - SCROLLBAR_LANE,
            y: b.y,
            w: SCROLLBAR_LANE,
            h: b.h,
        };
        let track = synthetic(frame, i, id("scrollbar"), lane, Style::new().group().z(1000), on);
        let thumb = Rect {
            x: b.x + b.w - SCROLLBAR_THUMB - 3.0,
            y: thumb_y,
            w: SCROLLBAR_THUMB,
            h: thumb_h,
        };
        synthetic(
            frame,
            track,
            id("thumb"),
            thumb,
            Style::new()
                .radius(SCROLLBAR_THUMB / 2.0)
                .bg("rgba(var(--ink),0.28)")
                .group_hover(StateStyle::new().bg("rgba(var(--ink),0.5)")),
            Handlers::default(),
        );
    }
}

/// Scrolls box `ident` of the window to `offset` px (clamped at the next render).
fn scroll_to(hwnd: HWND, ident: u64, offset: f32) {
    let Some(state) = state_of(hwnd) else { return };
    let changed = {
        let mut s = state.borrow_mut();
        let before = s.scroll.get(&ident).copied().unwrap_or(0.0);
        let max = s.scroll_max.get(&ident).copied().unwrap_or(0.0);
        let next = offset.clamp(0.0, max);
        s.scroll.insert(ident, next);
        (next - before).abs() > 0.01
    };
    if changed {
        render(hwnd);
    }
}

// ---------------------------------------------------------------- frames, paced by the display

/// A swap chain's frame latency object: a semaphore DXGI releases each time a presented frame
/// reaches the screen. One count is one frame the swap chain can take without `Present` waiting.
/// A window takes a count before it renders (`take`): on the UI thread when one is there already,
/// else the frame thread waits for it and hands it over (`ready`, WM_FRAME).
struct Latency {
    handle: HANDLE,
    /// A count the frame thread took for the window that the window has not used yet.
    ready: AtomicBool,
    /// Frames presented without a count: as many counts as these are surplus when they come
    /// back, and are dropped (else the swap chain would seem to take frames it cannot).
    debt: AtomicU32,
}

// The handle is a kernel object, usable from any thread; it is closed when the last owner drops.
unsafe impl Send for Latency {}
unsafe impl Sync for Latency {}

impl Latency {
    /// The frame latency object of a swap chain made with FRAME_LATENCY_WAITABLE_OBJECT, with at
    /// most one frame queued (as `SetMaximumFrameLatency(1)` on the device did before).
    fn of(swapchain: &IDXGISwapChain1) -> Option<Arc<Latency>> {
        let sc: IDXGISwapChain2 = swapchain.cast().ok()?;
        unsafe {
            sc.SetMaximumFrameLatency(1).ok()?;
            let handle = sc.GetFrameLatencyWaitableObject();
            (!handle.is_invalid()).then(|| {
                Arc::new(Latency {
                    handle,
                    ready: AtomicBool::new(false),
                    debt: AtomicU32::new(0),
                })
            })
        }
    }

    /// Takes the swap chain's next frame, waiting up to `wait_ms` for it; false if it has none.
    fn take(&self, wait_ms: u32) -> bool {
        let start = Instant::now();
        loop {
            if self.ready.swap(false, Ordering::AcqRel) {
                return true;
            }
            // In short slices: the frame thread may take the count meanwhile and hand it over.
            let left = wait_ms.saturating_sub(start.elapsed().as_millis() as u32);
            if unsafe { WaitForSingleObject(self.handle, left.min(4)) } == WAIT_OBJECT_0 {
                if self.settle() {
                    continue;
                }
                return true;
            }
            if left <= 4 {
                return self.ready.swap(false, Ordering::AcqRel);
            }
        }
    }

    /// A frame was presented without a count of its own.
    fn owe(&self) {
        self.debt.fetch_add(1, Ordering::AcqRel);
    }

    /// A count just taken pays off a frame presented without one: true if it did (it is not a
    /// frame the swap chain can take).
    fn settle(&self) -> bool {
        let mut d = self.debt.load(Ordering::Acquire);
        while d > 0 {
            match self
                .debt
                .compare_exchange(d, d - 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(now) => d = now,
            }
        }
        false
    }

    /// A frame taken but not presented (the view failed): the next render takes it.
    fn give_back(&self) {
        self.ready.store(true, Ordering::Release);
    }
}

impl Drop for Latency {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// WM_FRAME's wParam: the window has no swap chain to wait on and the screen was composed.
const FRAME_TICK: usize = 0;
/// The swap chain took a frame for the window (`Latency::ready`).
const FRAME_READY: usize = 1;
/// The window waited past `FRAME_DEADLINE`: it renders anyway.
const FRAME_LATE: usize = 2;

/// How long a window waits for its swap chain before it renders anyway: a frame that never
/// reaches the screen must not stop the window.
const FRAME_DEADLINE: Duration = Duration::from_millis(100);

/// A window waiting for a frame: its swap chain's latency object (None: it has none, it waits
/// for the next composition as all windows did before), since when.
struct Waiter {
    latency: Option<Arc<Latency>>,
    since: Instant,
}

type Waiting = Vec<(isize, Option<Arc<Latency>>, Instant)>;

struct Frames {
    waiting: Mutex<HashMap<isize, Waiter>>,
    /// Wakes the frame thread when a window starts waiting (an auto-reset event; 0 if none).
    wake: isize,
}

fn frames() -> &'static Frames {
    static FRAMES: OnceLock<Frames> = OnceLock::new();
    FRAMES.get_or_init(|| {
        std::thread::Builder::new()
            .name("frames".into())
            .spawn(frame_thread)
            .expect("frame thread");
        let wake = unsafe { CreateEventW(None, false, false, None) }.map_or(0, |h| h.0 as isize);
        Frames {
            waiting: Mutex::new(HashMap::new()),
            wake,
        }
    })
}

impl Frames {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<isize, Waiter>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Window `h` stops waiting (unless it waits again on another swap chain by now) and is woken.
    fn wake_window(&self, h: isize, latency: &Option<Arc<Latency>>, kind: usize) {
        {
            let mut w = self.lock();
            let same = w.get(&h).is_some_and(|x| match (&x.latency, latency) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            });
            if same {
                w.remove(&h);
            }
        }
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_FRAME, WPARAM(kind), LPARAM(0));
        }
    }

    /// Windows without a swap chain to wait on: woken once a frame has gone by.
    fn tick(&self, plain: &Waiting) {
        for (h, l, _) in plain {
            self.wake_window(*h, l, FRAME_TICK);
        }
    }
}

/// The frame thread: waits on the swap chains of the windows that want a frame, and wakes each
/// window when its swap chain can take one.
fn frame_thread() {
    let f = frames();
    let wake = HANDLE(f.wake as *mut _);
    loop {
        let list: Waiting = f.lock().iter().map(|(h, w)| (*h, w.latency.clone(), w.since)).collect();
        if list.is_empty() {
            if f.wake != 0 {
                unsafe { WaitForSingleObject(wake, INFINITE) };
            } else {
                std::thread::sleep(Duration::from_millis(4));
            }
            continue;
        }
        let (with, plain): (Waiting, Waiting) = list.into_iter().partition(|(_, l, _)| l.is_some());
        // A frame taken earlier and not used yet: that window can render now.
        let held = with
            .iter()
            .find(|(_, l, _)| l.as_ref().is_some_and(|l| l.ready.load(Ordering::Acquire)));
        if let Some((h, l, _)) = held {
            f.wake_window(*h, l, FRAME_READY);
            continue;
        }
        if with.is_empty() {
            // No swap chain to wait on: the next composition.
            unsafe {
                if DwmFlush().is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
            f.tick(&plain);
            continue;
        }
        let mut handles: Vec<HANDLE> = Vec::with_capacity(with.len().min(63) + 1);
        if f.wake != 0 {
            handles.push(wake);
        }
        let first = handles.len();
        // WaitForMultipleObjects takes at most 64 handles; the rest wait for a later turn.
        let waited = &with[..with.len().min(63)];
        handles.extend(waited.iter().filter_map(|(_, l, _)| l.as_ref().map(|l| l.handle)));
        let now = Instant::now();
        let due = waited
            .iter()
            .map(|(_, _, since)| *since + FRAME_DEADLINE)
            .min()
            .unwrap_or(now);
        let mut ms = due.saturating_duration_since(now).as_millis() as u32 + 1;
        if !plain.is_empty() {
            ms = ms.min(16);
        }
        if f.wake == 0 {
            ms = ms.min(4);
        }
        let r = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        let signalled = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if r == WAIT_TIMEOUT {
            f.tick(&plain);
            let now = Instant::now();
            for (h, l, since) in waited {
                if now >= *since + FRAME_DEADLINE {
                    f.wake_window(*h, l, FRAME_LATE);
                }
            }
        } else if r != WAIT_FAILED && (first..handles.len()).contains(&signalled) {
            let (h, l, _) = &waited[signalled - first];
            // A surplus count (a frame went out without one): the window waits on.
            if l.as_ref().is_some_and(|l| l.settle()) {
                continue;
            }
            if let Some(l) = l {
                l.ready.store(true, Ordering::Release);
            }
            f.wake_window(*h, l, FRAME_READY);
            f.tick(&plain);
        } else if r == WAIT_FAILED || signalled >= handles.len() {
            // A wait that cannot work (a handle gone): every waiting window renders now.
            for (h, l, _) in with.iter().chain(plain.iter()) {
                f.wake_window(*h, l, FRAME_LATE);
            }
        }
        // Else the wake event: a window started waiting; look again.
    }
}

/// Renders the window when its swap chain can take a frame: a render that could not have one
/// now, or an animation's next frame.
fn wait_for_frame(hwnd: HWND) {
    let Some(state) = state_of(hwnd) else { return };
    let latency = {
        let mut s = state.borrow_mut();
        s.pending = true;
        // Already waiting, unless the frame thread lost it (a WM_FRAME that never came).
        if s.waiting.is_some_and(|t| t.elapsed() < FRAME_DEADLINE * 3) {
            return;
        }
        s.waiting = Some(Instant::now());
        s.gfx.as_ref().and_then(|g| g.latency.clone())
    };
    let f = frames();
    f.lock().insert(
        hwnd.0 as isize,
        Waiter {
            latency,
            since: Instant::now(),
        },
    );
    if f.wake != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(f.wake as *mut _));
        }
    }
}

fn request_frame(hwnd: HWND) {
    wait_for_frame(hwnd);
}

// ---------------------------------------------------------------- input

fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

/// The hovered chain changed or the pointer moved: hover states, onHover, onPointerMove.
fn pointer_moved(hwnd: HWND) {
    let Some(state) = state_of(hwnd) else { return };
    let mut calls: Vec<Box<dyn FnOnce()>> = Vec::new();
    let mut repaint = false;
    {
        let mut s = state.borrow_mut();
        let Some(frame) = s.frame.as_ref() else { return };
        let (path, idents): (Vec<usize>, Vec<u64>) = match s.pointer {
            Some((x, y)) => {
                let path = hit(frame, x, y);
                let idents = path.iter().map(|&i| frame.nodes[i].ident).collect();
                (path, idents)
            }
            None => (Vec::new(), Vec::new()),
        };
        // Left: hover off, pointer leave. Entered: hover on. As in the DOM, every element left
        // hears it before any element entered: in tree order a move from an icon to the one
        // before it said "entered" first, and the left one's "left" then undid what the new one
        // had just started (the window preview's switch timer).
        let old: HashSet<u64> = s.hovered.iter().copied().collect();
        let new: HashSet<u64> = idents.iter().copied().collect();
        let mut entered: Calls = Vec::new();
        for n in &frame.nodes {
            let (was, is) = (old.contains(&n.ident), new.contains(&n.ident));
            if was != is {
                if n.style.hover.is_some() || n.style.group == Some(true) {
                    repaint = true;
                }
                if let Some(cb) = n.on.hover.clone() {
                    let call: Box<dyn FnOnce()> = Box::new(move || cb(is));
                    if is {
                        entered.push(call);
                    } else {
                        calls.push(call);
                    }
                }
                if !is && let Some(cb) = n.on.pointer_leave.clone() {
                    calls.push(Box::new(move || cb()));
                }
            }
        }
        calls.append(&mut entered);
        if let Some((x, y)) = s.pointer {
            for &i in path.iter().rev() {
                let n = &frame.nodes[i];
                if let Some(cb) = n.on.pointer_move.clone() {
                    let e = PointerEvent {
                        x,
                        y,
                        local_x: x - n.rect.x,
                        local_y: y - n.rect.y,
                        width: n.rect.w,
                        height: n.rect.h,
                    };
                    calls.push(Box::new(move || cb(e)));
                }
            }
            // A drag goes on wherever the pointer is, while the button is held (captured).
            if !s.pressed.is_empty() {
                for n in &frame.nodes {
                    if let Some(cb) = n.on.drag.clone()
                        && s.pressed.contains(&n.ident)
                    {
                        let e = PointerEvent {
                            x,
                            y,
                            local_x: x - n.rect.x,
                            local_y: y - n.rect.y,
                            width: n.rect.w,
                            height: n.rect.h,
                        };
                        calls.push(Box::new(move || cb(e)));
                    }
                }
            }
        }
        s.cursor = path.last().map_or(Cursor::Default, |&i| frame.nodes[i].cursor);
        s.hovered = idents;
        if let Some((x, y)) = s.pointer {
            drag_step(&mut s, x, y, &mut calls);
        }
    }
    if repaint {
        post_render(hwnd);
    }
    EVENT_WINDOW.with(|e| e.set(Some(hwnd.0 as isize)));
    for c in calls {
        crate::rt::guard("pointer", c);
    }
    EVENT_WINDOW.with(|e| e.set(None));
}

type Calls = Vec<Box<dyn FnOnce()>>;

/// The innermost element under (`x`, `y`) that `accepts`: shown, not inside `outside` (the
/// dragged element) and not clipped away; nested ones resolve to the smallest.
fn target_at(frame: &Frame, x: f32, y: f32, outside: Option<u64>, accepts: impl Fn(&FNode) -> bool) -> Option<usize> {
    let mut best: Option<(f32, usize)> = None;
    for (i, n) in frame.nodes.iter().enumerate() {
        if !accepts(n) || !n.rect.contains(x, y) || n.style.hidden == Some(true) || Some(n.ident) == outside {
            continue;
        }
        let mut ok = true;
        let mut p = n.parent;
        while let Some(k) = p {
            let a = &frame.nodes[k];
            if a.style.hidden == Some(true)
                || Some(a.ident) == outside
                || (a.style.clip == Some(true) && !a.rect.contains(x, y))
            {
                ok = false;
                break;
            }
            p = a.parent;
        }
        if !ok {
            continue;
        }
        let area = n.rect.w * n.rect.h;
        if best.is_none_or(|(b, _)| area < b) {
            best = Some((area, i));
        }
    }
    best.map(|(_, i)| i)
}

/// A pointer drag's next step at (`x`, `y`): past the threshold it starts (`onDragStart`), then
/// the drop target under the pointer is entered or left and the source gets `onDragMove`.
fn drag_step(s: &mut WinState, x: f32, y: f32, calls: &mut Calls) {
    let Some(frame) = s.frame.as_ref() else { return };
    let Some(drag) = s.drag.as_mut() else { return };
    match frame.nodes.iter().find(|n| n.ident == drag.source) {
        Some(n) => drag.on = n.on.clone(),
        None => {
            // The dragged element is gone (re-rendered away): the drag is cancelled.
            if let Some(d) = s.drag.take() {
                cancel_calls(d, calls);
            }
            return;
        }
    }
    if !drag.active {
        let (ox, oy) = drag.origin;
        if (x - ox).hypot(y - oy) < DRAG_THRESHOLD {
            return;
        }
        drag.active = true;
        if let Some(cb) = drag.on.drag_start.clone() {
            calls.push(Box::new(move || cb(Point { x: ox, y: oy })));
        }
    }
    let over = target_at(frame, x, y, Some(drag.source), |n| n.on.drop_target);
    let over_ident = over.map(|i| frame.nodes[i].ident);
    if over_ident != drag.over.as_ref().map(|o| o.0) {
        if let Some((_, h)) = drag.over.take()
            && let Some(cb) = h.drag_leave
        {
            calls.push(Box::new(move || cb()));
        }
        if let Some(i) = over {
            let h = frame.nodes[i].on.clone();
            if let Some(cb) = h.drag_enter.clone() {
                let id = drag.id.clone();
                calls.push(Box::new(move || cb(&id)));
            }
            drag.over = Some((frame.nodes[i].ident, h));
        }
    } else if let Some(i) = over {
        drag.over = Some((frame.nodes[i].ident, frame.nodes[i].on.clone()));
    }
    if let Some(cb) = drag.on.drag_move.clone() {
        let e = DragMove {
            x,
            y,
            over: over.and_then(|i| frame.nodes[i].id.clone()),
        };
        calls.push(Box::new(move || cb(e)));
    }
}

/// What a cancelled drag sends: the target under it is left, the source's `onDragEnd` cancelled.
fn cancel_calls(drag: PointerDrag, calls: &mut Calls) {
    if !drag.active {
        return;
    }
    if let Some((_, h)) = drag.over
        && let Some(cb) = h.drag_leave
    {
        calls.push(Box::new(move || cb()));
    }
    if let Some(cb) = drag.on.drag_end {
        calls.push(Box::new(move || cb(true)));
    }
}

/// Cancels the window's pointer drag (Esc, capture lost); true when one was going on.
fn cancel_drag(hwnd: HWND) -> bool {
    let Some(state) = state_of(hwnd) else { return false };
    let mut calls = Calls::new();
    let active = {
        let Ok(mut s) = state.try_borrow_mut() else {
            return false;
        };
        match s.drag.take() {
            Some(d) => {
                let active = d.active;
                cancel_calls(d, &mut calls);
                s.pressed.clear();
                active
            }
            None => false,
        }
    };
    if active {
        unsafe {
            let _ = ReleaseCapture();
        }
        post_render(hwnd);
    }
    for c in calls {
        crate::rt::guard("drag", c);
    }
    active
}

/// Moves the keyboard focus to element `to` (None: no element), telling both sides.
fn set_focus(s: &mut WinState, to: Option<u64>, calls: &mut Calls) {
    if s.focused == to {
        return;
    }
    let Some(frame) = s.frame.as_ref() else { return };
    let handlers = |ident: u64| frame.nodes.iter().find(|n| n.ident == ident).map(|n| n.on.clone());
    if let Some(old) = s.focused.and_then(handlers)
        && let Some(cb) = old.focus
    {
        calls.push(Box::new(move || cb(false)));
    }
    if let Some(new) = to.and_then(handlers)
        && let Some(cb) = new.focus
    {
        calls.push(Box::new(move || cb(true)));
    }
    s.focused = to;
}

/// Gives the keyboard focus to the element with `id` (a text field opened for editing).
pub fn focus_id(window: &Window, id: &str) {
    let Some(state) = state_of(window.hwnd) else { return };
    let mut calls = Calls::new();
    {
        let mut s = state.borrow_mut();
        let to = s.frame.as_ref().and_then(|f| f.find_id(id)).map(|n| n.ident);
        if to.is_some() {
            set_focus(&mut s, to, &mut calls);
        }
    }
    post_render(window.hwnd);
    for c in calls {
        crate::rt::guard("focus", c);
    }
}

fn key_state(vk: u16) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk as i32) < 0 }
}

fn key_with_modifiers(vk: u32) -> Key {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};
    Key {
        vk,
        ctrl: key_state(VK_CONTROL.0),
        shift: key_state(VK_SHIFT.0),
        alt: key_state(VK_MENU.0),
        win: key_state(VK_LWIN.0) || key_state(VK_RWIN.0),
    }
}

/// WM_SYSKEYDOWN (a key with Alt, F10): only to the focused element (a shortcut field); the
/// rest goes on to Windows (Alt+F4, the window menu).
fn sys_key_down(hwnd: HWND, vk: u32) -> bool {
    let Some(state) = state_of(hwnd) else { return false };
    let focused = {
        let s = state.borrow();
        let frame = s.frame.as_ref();
        s.focused
            .and_then(|f| frame?.nodes.iter().find(|n| n.ident == f))
            .and_then(|n| n.on.key_down.clone())
    };
    let key = key_with_modifiers(vk);
    focused.is_some_and(|cb| crate::rt::guard("key", || cb(key)).unwrap_or(false))
}

/// WM_KEYDOWN: Esc cancels a drag; then the focused element, then (Esc) the topmost `onEscape`,
/// then the window's own key hook.
fn key_down(hwnd: HWND, vk: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    if vk == VK_ESCAPE.0 as u32 && cancel_drag(hwnd) {
        return true;
    }
    let Some(state) = state_of(hwnd) else { return false };
    let key = key_with_modifiers(vk);
    let (focused, escape, hook) = {
        let s = state.borrow();
        let frame = s.frame.as_ref();
        let focused = s
            .focused
            .and_then(|f| frame?.nodes.iter().find(|n| n.ident == f))
            .and_then(|n| n.on.key_down.clone());
        let escape = frame.and_then(|f| f.nodes.iter().rev().find_map(|n| n.on.escape.clone()));
        (focused, escape, s.on_key.clone())
    };
    if let Some(cb) = focused
        && crate::rt::guard("key", || cb(key)).unwrap_or(false)
    {
        return true;
    }
    if vk == VK_ESCAPE.0 as u32
        && let Some(cb) = escape
    {
        crate::rt::guard("escape", || cb());
        return true;
    }
    if let Some(cb) = hook {
        crate::rt::guard("key", || cb(vk));
        return true;
    }
    false
}

/// WM_CHAR: a typed character, to the focused element.
fn char_input(hwnd: HWND, c: char) {
    if c.is_control() {
        return;
    }
    let Some(state) = state_of(hwnd) else { return };
    let cb = {
        let s = state.borrow();
        s.focused
            .and_then(|f| s.frame.as_ref()?.nodes.iter().find(|n| n.ident == f))
            .and_then(|n| n.on.char_input.clone())
    };
    if let Some(cb) = cb {
        crate::rt::guard("char", || cb(c));
    }
}

/// The window has lost the keyboard: the focused element is blurred.
fn blur(hwnd: HWND) {
    let Some(state) = state_of(hwnd) else { return };
    let mut calls = Calls::new();
    {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        set_focus(&mut s, None, &mut calls);
    }
    if !calls.is_empty() {
        post_render(hwnd);
    }
    for c in calls {
        crate::rt::guard("focus", c);
    }
}

fn button(hwnd: HWND, down: bool, right: bool) {
    let Some(state) = state_of(hwnd) else { return };
    let mut calls: Vec<Box<dyn FnOnce()>> = Vec::new();
    {
        let mut guard = state.borrow_mut();
        let s = &mut *guard;
        let Some((x, y)) = s.pointer else { return };
        if !right && !down && s.drag.as_ref().is_some_and(|d| d.active) {
            drop_drag(s, x, y, &mut calls);
            drop(guard);
            unsafe {
                let _ = ReleaseCapture();
            }
            render(hwnd);
            for c in calls {
                crate::rt::guard("drop", c);
            }
            return;
        }
        if !right && down {
            press_extras(s, x, y, &mut calls);
        }
        let Some(frame) = s.frame.as_ref() else { return };
        let path = hit(frame, x, y);
        if down {
            let target = path.iter().rev().find_map(|&i| frame.nodes[i].id.clone());
            for (_, hook) in PRESS_HOOKS.with(|h| h.borrow().clone()) {
                let target = target.clone();
                calls.insert(0, Box::new(move || hook(hwnd, target)));
            }
        }
        let event = |n: &FNode| PointerEvent {
            x,
            y,
            local_x: x - n.rect.x,
            local_y: y - n.rect.y,
            width: n.rect.w,
            height: n.rect.h,
        };
        if right {
            if !down
                && let Some(&i) = path.iter().rev().find(|&&i| frame.nodes[i].on.context_menu.is_some())
                && let Some(cb) = frame.nodes[i].on.context_menu.clone()
            {
                calls.push(Box::new(move || cb(Point { x, y })));
            }
        } else if down {
            for &i in path.iter().rev() {
                if let Some(cb) = frame.nodes[i].on.pointer_down.clone() {
                    let e = event(&frame.nodes[i]);
                    calls.push(Box::new(move || cb(e)));
                }
            }
            if let Some(&i) = path.iter().rev().find(|&&i| frame.nodes[i].on.drag.is_some())
                && let Some(cb) = frame.nodes[i].on.drag.clone()
            {
                let e = event(&frame.nodes[i]);
                calls.push(Box::new(move || cb(e)));
            }
            s.pressed = path.iter().map(|&i| frame.nodes[i].ident).collect();
            unsafe {
                SetCapture(hwnd);
            }
        } else {
            let pressed: HashSet<u64> = s.pressed.iter().copied().collect();
            for &i in path.iter().rev() {
                if let Some(cb) = frame.nodes[i].on.pointer_up.clone() {
                    let e = event(&frame.nodes[i]);
                    calls.push(Box::new(move || cb(e)));
                }
            }
            // A click: the deepest clickable element under the pointer that the press began on.
            if let Some(&i) = path.iter().rev().find(|&&i| frame.nodes[i].on.click.is_some())
                && pressed.contains(&frame.nodes[i].ident)
                && let Some(cb) = frame.nodes[i].on.click.clone()
            {
                calls.push(Box::new(move || cb()));
            }
            s.pressed.clear();
            s.drag = None;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }
    render(hwnd);
    for c in calls {
        crate::rt::guard("click", c);
    }
}

/// A left press: a pending drag of the pressed element when it is draggable, the keyboard focus
/// to the focusable element under the pointer (or none), and double clicks.
fn press_extras(s: &mut WinState, x: f32, y: f32, calls: &mut Calls) {
    let Some(frame) = s.frame.as_ref() else { return };
    let path = hit(frame, x, y);
    // The pressed element: the deepest one under the pointer that takes the pointer.
    let pressed = path.iter().rev().copied().find(|&i| frame.nodes[i].on.takes_pointer());
    s.drag = pressed.filter(|&i| frame.nodes[i].on.draggable).map(|i| {
        let n = &frame.nodes[i];
        PointerDrag {
            source: n.ident,
            id: n.id.clone().unwrap_or_default(),
            on: n.on.clone(),
            origin: (x, y),
            active: false,
            over: None,
        }
    });
    let focus = path
        .iter()
        .rev()
        .find(|&&i| frame.nodes[i].on.focusable)
        .map(|&i| frame.nodes[i].ident);
    // Double click: a second press on the same element, soon and close enough.
    let target = path
        .iter()
        .rev()
        .find(|&&i| frame.nodes[i].on.double_click.is_some())
        .copied();
    let now = Instant::now();
    match target {
        Some(i) => {
            let n = &frame.nodes[i];
            let limit = std::time::Duration::from_millis(unsafe {
                windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime()
            } as u64);
            let second = s.last_press.is_some_and(|(t, ident, (px, py))| {
                ident == n.ident && now.duration_since(t) <= limit && (x - px).hypot(y - py) < DRAG_THRESHOLD
            });
            if second {
                if let Some(cb) = n.on.double_click.clone() {
                    let e = PointerEvent {
                        x,
                        y,
                        local_x: x - n.rect.x,
                        local_y: y - n.rect.y,
                        width: n.rect.w,
                        height: n.rect.h,
                    };
                    calls.push(Box::new(move || cb(e)));
                }
                s.last_press = None;
            } else {
                s.last_press = Some((now, n.ident, (x, y)));
            }
        }
        None => s.last_press = None,
    }
    set_focus(s, focus, calls);
}

/// The release of an active drag: the drop target under the pointer gets `onDrop`, the source
/// `onDragEnd` (not cancelled). No click follows.
fn drop_drag(s: &mut WinState, x: f32, y: f32, calls: &mut Calls) {
    let Some(drag) = s.drag.take() else { return };
    s.pressed.clear();
    let Some(frame) = s.frame.as_ref() else { return };
    let source = frame
        .nodes
        .iter()
        .find(|n| n.ident == drag.source)
        .map(|n| n.on.clone())
        .unwrap_or(drag.on);
    if let Some(i) = target_at(frame, x, y, Some(drag.source), |n| n.on.drop_target)
        && let Some(cb) = frame.nodes[i].on.drop.clone()
    {
        let e = DropEvent {
            source: drag.id.clone(),
            x,
            y,
        };
        calls.push(Box::new(move || cb(e)));
    }
    if let Some(cb) = source.drag_end {
        calls.push(Box::new(move || cb(false)));
    }
}

/// Files dragged in from the system (`file_drop`), at window point (`x`, `y`) logical px.
pub(super) enum FileEvent {
    Enter(Vec<String>),
    Over,
    Leave,
    Drop,
}

/// An OLE drag of files over the window: the file drop target under the pointer is entered or
/// left, and gets the drop. True when a target is under the pointer (the drop is accepted).
pub(super) fn file_drag(hwnd: HWND, event: FileEvent, screen: (i32, i32)) -> bool {
    let Some(state) = state_of(hwnd) else { return false };
    let mut calls = Calls::new();
    let accepted = {
        let Ok(mut guard) = state.try_borrow_mut() else {
            return false;
        };
        let s = &mut *guard;
        let mut p = POINT {
            x: screen.0,
            y: screen.1,
        };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut p);
        }
        let (x, y) = (p.x as f32 / s.scale, p.y as f32 / s.scale);
        if let FileEvent::Enter(paths) = &event {
            s.file.paths = paths.clone();
        }
        let over = match (&event, s.frame.as_ref()) {
            (FileEvent::Leave, _) | (_, None) => None,
            (_, Some(frame)) => target_at(frame, x, y, None, |n| n.on.file_drop_target)
                .map(|i| (frame.nodes[i].ident, frame.nodes[i].on.clone())),
        };
        let paths = s.file.paths.clone();
        let dropping = matches!(event, FileEvent::Drop);
        if over.as_ref().map(|o| o.0) != s.file.over.as_ref().map(|o| o.0) || dropping {
            if let Some((_, h)) = s.file.over.take()
                && !dropping
                && let Some(cb) = h.file_drag_leave
            {
                calls.push(Box::new(move || cb()));
            }
            if let Some((_, h)) = &over
                && !dropping
                && let Some(cb) = h.file_drag_enter.clone()
            {
                let paths = paths.clone();
                calls.push(Box::new(move || cb(&paths)));
            }
        }
        let accepted = over.is_some();
        if dropping {
            if let Some((_, h)) = over
                && let Some(cb) = h.file_drop
            {
                let e = FileDrop {
                    paths: paths.clone(),
                    x,
                    y,
                };
                calls.push(Box::new(move || cb(e)));
            }
            s.file = FileDrag::default();
        } else if matches!(event, FileEvent::Leave) {
            s.file = FileDrag::default();
        } else {
            s.file.over = over;
        }
        accepted
    };
    for c in calls {
        crate::rt::guard("file-drop", c);
    }
    accepted
}

/// Middle button: a `middle_click` on the deepest element that took both the press and the release.
fn middle(hwnd: HWND, down: bool) {
    let Some(state) = state_of(hwnd) else { return };
    let cb = {
        let mut s = state.borrow_mut();
        let Some((x, y)) = s.pointer else { return };
        let Some(frame) = s.frame.as_ref() else { return };
        let path = hit(frame, x, y);
        if down {
            let idents = path.iter().map(|&i| frame.nodes[i].ident).collect();
            s.middle = idents;
            return;
        }
        let cb = path
            .iter()
            .rev()
            .find(|&&i| frame.nodes[i].on.middle_click.is_some())
            .filter(|&&i| s.middle.contains(&frame.nodes[i].ident))
            .and_then(|&i| frame.nodes[i].on.middle_click.clone());
        s.middle.clear();
        cb
    };
    if let Some(cb) = cb {
        crate::rt::guard("middle-click", || cb());
    }
}

/// Pixels a wheel notch scrolls a `Scroll` box (three lines, as Windows' default).
const WHEEL_STEP: f32 = 48.0;

fn wheel(hwnd: HWND, delta: f32) {
    let Some(state) = state_of(hwnd) else { return };
    enum Target {
        Handler(Rc<dyn Fn(f32)>),
        Scroll(u64, f32),
    }
    let target = {
        let s = state.borrow();
        let (Some((x, y)), Some(frame)) = (s.pointer, s.frame.as_ref()) else {
            return;
        };
        let path = hit(frame, x, y);
        // The deepest element that takes the wheel: its own handler, or a scroll box with room.
        path.iter().rev().find_map(|&i| {
            let n = &frame.nodes[i];
            if let Some(cb) = n.on.wheel.clone() {
                return Some(Target::Handler(cb));
            }
            let max = s.scroll_max.get(&n.ident).copied().unwrap_or(0.0);
            (n.tag == Tag::Scroll && max > 0.0)
                .then(|| Target::Scroll(n.ident, s.scroll.get(&n.ident).copied().unwrap_or(0.0)))
        })
    };
    match target {
        Some(Target::Handler(cb)) => {
            crate::rt::guard("wheel", || cb(delta));
        }
        Some(Target::Scroll(ident, off)) => scroll_to(hwnd, ident, off - delta * WHEEL_STEP),
        None => {}
    }
}

fn set_cursor(c: Cursor) {
    let id = match c {
        Cursor::None => {
            unsafe { SetCursor(None) };
            return;
        }
        Cursor::Pointer | Cursor::Grab | Cursor::Grabbing => IDC_HAND,
        Cursor::Text => IDC_IBEAM,
        Cursor::Move => IDC_SIZEALL,
        Cursor::NotAllowed => IDC_NO,
        Cursor::EwResize => IDC_SIZEWE,
        Cursor::NsResize => IDC_SIZENS,
        Cursor::Crosshair => IDC_CROSS,
        Cursor::Auto | Cursor::Default => IDC_ARROW,
    };
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, id) {
            SetCursor(cursor);
        }
    }
}

/// WM_NCHITTEST of a `custom_frame` window: the resize borders, the title bar's drag regions
/// (where no button takes the press) as the caption, the rest the client area.
fn nc_hit(hwnd: HWND, state: &Rc<RefCell<WinState>>, lp: LPARAM) -> LRESULT {
    let (sx, sy) = lparam_point(lp);
    let mut p = POINT { x: sx, y: sy };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    let Ok(s) = state.try_borrow() else {
        return LRESULT(HTCLIENT as isize);
    };
    let (w, h) = (s.size.0 as i32, s.size.1 as i32);
    let border = (6.0 * s.scale).round() as i32;
    if !unsafe { IsZoomed(hwnd).as_bool() } {
        let left = p.x < border;
        let right = p.x >= w - border;
        let top = p.y < border;
        let bottom = p.y >= h - border;
        let code = match (left, right, top, bottom) {
            (true, _, true, _) => Some(HTTOPLEFT),
            (_, true, true, _) => Some(HTTOPRIGHT),
            (true, _, _, true) => Some(HTBOTTOMLEFT),
            (_, true, _, true) => Some(HTBOTTOMRIGHT),
            (true, ..) => Some(HTLEFT),
            (_, true, ..) => Some(HTRIGHT),
            (_, _, true, _) => Some(HTTOP),
            (.., true) => Some(HTBOTTOM),
            _ => None,
        };
        if let Some(code) = code {
            return LRESULT(code as isize);
        }
    }
    let (x, y) = (p.x as f32 / s.scale, p.y as f32 / s.scale);
    if let Some(frame) = s.frame.as_ref() {
        let path = hit(frame, x, y);
        let target = path
            .iter()
            .rev()
            .find(|&&i| frame.nodes[i].on.takes_pointer() || frame.nodes[i].on.drag_region);
        if target.is_some_and(|&i| frame.nodes[i].on.drag_region) {
            return LRESULT(HTCAPTION as isize);
        }
    }
    LRESULT(HTCLIENT as isize)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(state) = state_of(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    match msg {
        WM_APPBAR => {
            // ABN_POSCHANGED: another AppBar or the taskbar moved; take the strip again.
            if wp.0 as u32 == windows::Win32::UI::Shell::ABN_POSCHANGED {
                let bar = state.borrow().appbar;
                if let Some((edge, size, overlap)) = bar {
                    place_app_bar(hwnd, edge, size, overlap);
                }
            }
            LRESULT(0)
        }
        WM_RENDER => {
            note_cause("data");
            render_paced(hwnd, Pace::Next);
            LRESULT(0)
        }
        WM_FRAME => {
            // Rendered meanwhile (a click, a resize): nothing more to draw.
            let pending = {
                let mut s = state.borrow_mut();
                s.waiting = None;
                s.pending
            };
            if pending {
                note_cause("frame");
                render_paced(hwnd, if wp.0 == FRAME_LATE { Pace::Late } else { Pace::Next });
            }
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(hwnd, None);
            }
            post_render(hwnd);
            LRESULT(0)
        }
        WM_SIZE => {
            let (w, h) = ((lp.0 & 0xffff) as u32, ((lp.0 >> 16) & 0xffff) as u32);
            {
                let mut s = state.borrow_mut();
                if s.size != (w, h) && w > 0 && h > 0 {
                    s.size = (w, h);
                    let scale = s.scale;
                    if let Some(g) = s.gfx.as_mut()
                        && let Err(error) = resize_gfx(g, (w, h), scale)
                    {
                        elog!("[window] resize: {error}");
                        s.gfx = None;
                        s.waiting = None;
                        s.bitmaps.clear();
                    }
                }
            }
            render(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as f32;
            state.borrow_mut().scale = dpi / 96.0;
            {
                // New graphics at the new DPI: a wait on the old swap chain is over, and what
                // the painter kept belongs to the old device.
                let mut s = state.borrow_mut();
                s.gfx = None;
                s.waiting = None;
                s.bitmaps.clear();
            }
            let r = unsafe { &*(lp.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            post_render(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (px, py) = lparam_point(lp);
            {
                let mut s = state.borrow_mut();
                s.pointer = Some((px as f32 / s.scale, py as f32 / s.scale));
                if !s.tracking {
                    s.tracking = true;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
            }
            pointer_moved(hwnd);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            {
                let mut s = state.borrow_mut();
                s.tracking = false;
                if s.pressed.is_empty() {
                    s.pointer = None;
                }
            }
            pointer_moved(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
            if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) && state.borrow().options.no_activate {
                press_activate(hwnd);
            }
            let (px, py) = lparam_point(lp);
            {
                let mut s = state.borrow_mut();
                s.pointer = Some((px as f32 / s.scale, py as f32 / s.scale));
            }
            button(
                hwnd,
                matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN),
                matches!(msg, WM_RBUTTONDOWN | WM_RBUTTONUP),
            );
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let (px, py) = lparam_point(lp);
            {
                let mut s = state.borrow_mut();
                s.pointer = Some((px as f32 / s.scale, py as f32 / s.scale));
            }
            middle(hwnd, msg == WM_MBUTTONDOWN);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / WHEEL_DELTA as f32;
            let (sx, sy) = lparam_point(lp);
            let mut p = POINT { x: sx, y: sy };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut p);
            }
            {
                let mut s = state.borrow_mut();
                s.pointer = Some((p.x as f32 / s.scale, p.y as f32 / s.scale));
            }
            wheel(hwnd, delta);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            set_cursor(state.borrow().cursor);
            LRESULT(1)
        }
        WM_MOUSEACTIVATE if state.borrow().options.no_activate => LRESULT(MA_NOACTIVATE as isize),
        // Alt+F4 while a window that takes no activation is in front (the dock, after a press over
        // a full-screen app): it stays. Such windows are closed only by `close`.
        WM_CLOSE if state.borrow().options.no_activate => LRESULT(0),
        WM_ACTIVATE => {
            let cb = state.borrow().on_activate.clone();
            if let Some(cb) = cb {
                let other = HWND(lp.0 as *mut _);
                let other = (!other.is_invalid()).then_some(other);
                let active = (wp.0 & 0xffff) as u32 != WA_INACTIVE;
                if !active && PRESS_ACTIVATING.with(Cell::get) {
                    // Losing the activation to a press that takes the foreground: the popup's light
                    // dismiss runs once the switch is done. Hidden in the middle of it, the active
                    // popup would make Windows activate another window (the full-screen app).
                    crate::rt::set_timeout(0, move || {
                        crate::rt::guard("activate", || cb(false, other));
                    });
                } else {
                    crate::rt::guard("activate", || cb(active, other));
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_KEYDOWN => {
            if key_down(hwnd, wp.0 as u32) {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_SYSKEYDOWN => {
            if sys_key_down(hwnd, wp.0 as u32) {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wp.0 as u32) {
                char_input(hwnd, c);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            blur(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_CAPTURECHANGED => {
            // Another window took the mouse (a menu, Alt+Tab): a drag in progress is cancelled.
            if HWND(lp.0 as *mut _) != hwnd {
                cancel_drag(hwnd);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_NCCALCSIZE if wp.0 != 0 && state.borrow().options.custom_frame => {
            // The client area is the whole window: the app draws its own title bar. Maximized, the
            // window hangs over the screen by its frame, which is taken off again.
            if unsafe { IsZoomed(hwnd).as_bool() } {
                let params = unsafe { &mut *(lp.0 as *mut NCCALCSIZE_PARAMS) };
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let frame = unsafe {
                    windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXFRAME, dpi)
                        + windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                };
                let r = &mut params.rgrc[0];
                r.left += frame;
                r.top += frame;
                r.right -= frame;
                r.bottom -= frame;
            }
            LRESULT(0)
        }
        WM_NCHITTEST if state.borrow().options.custom_frame => nc_hit(hwnd, &state, lp),
        WM_GETMINMAXINFO => {
            let (w, h, scale) = {
                let s = state.borrow();
                (s.options.min_width, s.options.min_height, s.scale)
            };
            if w > 0 || h > 0 {
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize.x = (w as f32 * scale).round() as i32;
                info.ptMinTrackSize.y = (h as f32 * scale).round() as i32;
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let closed = state.borrow_mut().on_closed.take();
            if state.borrow().drop_registered {
                super::file_drop::revoke(hwnd);
            }
            WINDOWS.with(|w| w.borrow_mut().remove(&(hwnd.0 as isize)));
            if let Some(cb) = closed {
                crate::rt::guard("closed", || cb());
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
