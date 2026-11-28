//! What Tarve's `windowThumbnail`, `peekWindow` and `setWindowPeek` do for the window previews:
//! live DWM thumbnails of other windows drawn into ours, Aero Peek of one window, and the DWM
//! attributes that keep a popup out of the peek and without open/close animations.

use std::ffi::c_void;

use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

use super::win32::Rect;

/// A live picture of `source` that DWM draws into a window of ours; unregistered when dropped.
pub struct Thumbnail {
    handle: isize,
    pub source: HWND,
}

impl Thumbnail {
    /// Registers a thumbnail of `source` drawn into `dest`; None when the source went away.
    pub fn new(dest: HWND, source: HWND) -> Option<Thumbnail> {
        unsafe { DwmRegisterThumbnail(dest, source) }
            .ok()
            .map(|handle| Thumbnail { handle, source })
    }

    /// The source window's size as DWM draws it (physical px).
    pub fn source_size(&self) -> (i32, i32) {
        unsafe { DwmQueryThumbnailSourceSize(self.handle) }.map_or((0, 0), |s| (s.cx, s.cy))
    }

    /// Where it is drawn in the destination window (physical px, client coordinates), which part
    /// of the source (window coordinates; None: all of it), and whether it shows.
    pub fn update(&self, dest: Rect, source: Option<Rect>, visible: bool) {
        let mut flags = DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY;
        let rect = |r: Rect| RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        let mut props = DWM_THUMBNAIL_PROPERTIES {
            rcDestination: rect(dest),
            opacity: 255,
            fVisible: BOOL::from(visible),
            fSourceClientAreaOnly: BOOL::from(false),
            ..Default::default()
        };
        if let Some(s) = source {
            flags |= DWM_TNP_RECTSOURCE;
            props.rcSource = rect(s);
        }
        props.dwFlags = flags;
        unsafe {
            let _ = DwmUpdateThumbnailProperties(self.handle, &props);
        }
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.handle);
        }
    }
}

fn set_bool(hwnd: HWND, attribute: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, on: bool) {
    let value = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attribute,
            &value as *const BOOL as *const c_void,
            size_of::<BOOL>() as u32,
        );
    }
}

/// Stays visible while another window is peeked (DWMWA_EXCLUDED_FROM_PEEK).
pub fn exclude_from_peek(hwnd: HWND) {
    set_bool(hwnd, DWMWA_EXCLUDED_FROM_PEEK, true);
}

/// Shows and hides at once, without DWM's window open/close animation.
pub fn disable_transitions(hwnd: HWND) {
    set_bool(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, true);
}

/// dwmapi's DwmpActivateLivePreview (ordinal 113), what the taskbar's thumbnails peek with.
type LivePreview = unsafe extern "system" fn(BOOL, HWND, HWND, u32, usize) -> i32;

fn live_preview() -> Option<LivePreview> {
    unsafe {
        let module = LoadLibraryW(w!("dwmapi.dll")).ok()?;
        let f = GetProcAddress(module, PCSTR(113 as *const u8))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, LivePreview>(f))
    }
}

/// Aero Peek: every other window fades to glass and `target` shows where it is, as when the
/// pointer rests on a taskbar thumbnail; `keep_visible` stays above it (the preview itself).
/// None ends the peek.
pub fn peek_window(target: Option<HWND>, keep_visible: Option<HWND>) {
    let Some(f) = live_preview() else { return };
    unsafe {
        match target {
            Some(t) => {
                f(BOOL::from(true), t, keep_visible.unwrap_or_default(), 1, 0);
            }
            None => {
                f(BOOL::from(false), HWND::default(), HWND::default(), 1, 0);
            }
        }
    }
}
