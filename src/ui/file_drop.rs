//! Files dragged in from the system: each window with a file drop target (`on_file_drop`) is an
//! OLE drop target (RegisterDragDrop), as Tarve's `fileDropTarget` was. Explorer's drag calls it
//! on the UI thread; the window finds the target under the pointer (`window::file_drag`).

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::implement;

use super::window::{FileEvent, file_drag};

thread_local! {
    static OLE: Cell<bool> = const { Cell::new(false) };
}

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    accepted: RefCell<bool>,
}

fn effect(accepted: bool) -> DROPEFFECT {
    if accepted { DROPEFFECT_COPY } else { DROPEFFECT_NONE }
}

/// The paths of a data object's files (CF_HDROP), as Explorer hands them over.
fn paths_of(data: &IDataObject) -> Vec<String> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return out;
        };
        let global = medium.u.hGlobal;
        let ptr = GlobalLock(global);
        if !ptr.is_null() {
            let drop = HDROP(ptr);
            let count = DragQueryFileW(drop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(drop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                out.push(String::from_utf16_lossy(&buf[..n]));
            }
            let _ = GlobalUnlock(global);
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect_out: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let paths = data.map(paths_of).unwrap_or_default();
        let accepted = !paths.is_empty() && file_drag(self.hwnd, FileEvent::Enter(paths), (pt.x, pt.y));
        *self.accepted.borrow_mut() = accepted;
        if !effect_out.is_null() {
            unsafe { *effect_out = effect(accepted) };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect_out: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let accepted = file_drag(self.hwnd, FileEvent::Over, (pt.x, pt.y));
        *self.accepted.borrow_mut() = accepted;
        if !effect_out.is_null() {
            unsafe { *effect_out = effect(accepted) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        file_drag(self.hwnd, FileEvent::Leave, (0, 0));
        Ok(())
    }

    fn Drop(
        &self,
        _data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect_out: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let accepted = file_drag(self.hwnd, FileEvent::Drop, (pt.x, pt.y));
        if !effect_out.is_null() {
            unsafe { *effect_out = effect(accepted) };
        }
        Ok(())
    }
}

/// Makes `hwnd` take files dragged in from the system.
pub fn register(hwnd: HWND) {
    unsafe {
        if !OLE.with(|o| o.replace(true)) {
            // OLE on top of the UI thread's apartment (drag & drop needs it, not just COM).
            if let Err(error) = OleInitialize(None) {
                elog!("[file-drop] OleInitialize: {error}");
            }
        }
        let target: IDropTarget = Target {
            hwnd,
            accepted: RefCell::new(false),
        }
        .into();
        if let Err(error) = RegisterDragDrop(hwnd, &target) {
            elog!("[file-drop] RegisterDragDrop: {error}");
        }
    }
}

/// Stops taking files (the window is going away).
pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}
