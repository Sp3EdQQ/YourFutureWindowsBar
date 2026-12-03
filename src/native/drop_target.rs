//! Port of `src/native/drop-target.ts`: files dropped on a taskbar button, handed over as Explorer
//! does: the shell's own drop target of the pinned item (the .lnk, the program or
//! shell:AppsFolder\<AUMID>) gets a data object of the files through IDropTarget, so the app
//! starts with them exactly as when they are dropped on that shortcut in Explorer (arguments,
//! working folder, packaged-app activation included). A folder's drop target (the folder stack)
//! moves or copies the files by Explorer's own rules; `HeldDrop` holds it through the drag, so
//! the pointer shows which it will be.
//!
//! The dock's window itself is an OLE drop target through the UI engine (`on_file_drop`,
//! ui::file_drop); this module only forwards the drop to the shell item.

use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropTarget};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFUIObject, IShellItem, IShellItemArray, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};
use windows::core::HSTRING;

/// IDataObject of `paths` from the shell (IShellItemArray → BHID_DataObject), as Explorer builds it.
fn data_object_of(paths: &[String]) -> Option<IDataObject> {
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
    let result = (|| unsafe {
        for p in paths {
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None).ok()?;
            if pidl.is_null() {
                return None;
            }
            pidls.push(pidl);
        }
        let list: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
        let array: IShellItemArray = SHCreateShellItemArrayFromIDLists(&list).ok()?;
        array.BindToHandler::<_, IDataObject>(None, &BHID_DataObject).ok()
    })();
    for pidl in pidls {
        unsafe { CoTaskMemFree(Some(pidl as *const _)) };
    }
    result
}

/// The shell's IDropTarget of a shell item (shortcut, program, packaged app), or None.
fn drop_target_of(target: &str) -> Option<IDropTarget> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        item.BindToHandler::<_, IDropTarget>(None, &BHID_SFUIObject).ok()
    }
}

/// The mouse buttons of a key state (MK_LBUTTON, MK_RBUTTON, MK_MBUTTON): released at the drop.
const BUTTONS: u32 = 0x1 | 0x2 | 0x10;

/// A drag of files held over a shell item (a folder), as Explorer holds one: the item's own drop
/// target says, as the keys change, what a drop would do (move on the same drive, copy to another,
/// Ctrl copies, Shift moves, Alt links: Explorer's rules), and then takes the drop or the leave.
/// Unfinished, it is left (DragLeave) when it goes.
pub struct HeldDrop {
    data: IDataObject,
    target: IDropTarget,
    done: bool,
}

impl HeldDrop {
    /// Enters the drag of `paths` over `target` with the key state `keys` (MK_*), at `point`
    /// (screen px): the drop it holds and the effect a drop would have now (DROPEFFECT_*, 0: none).
    /// None when the item takes no drop at all.
    pub fn enter(target: &str, paths: &[String], keys: u32, point: (i32, i32)) -> Option<(HeldDrop, u32)> {
        if paths.is_empty() {
            return None;
        }
        let data = data_object_of(paths)?;
        let target = drop_target_of(target)?;
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let pt = POINTL { x: point.0, y: point.1 };
        unsafe { target.DragEnter(&data, MODIFIERKEYS_FLAGS(keys), pt, &mut effect) }.ok()?;
        Some((
            HeldDrop {
                data,
                target,
                done: false,
            },
            effect.0,
        ))
    }

    /// The drag moved or the keys changed: the effect a drop would have now.
    pub fn over(&self, keys: u32, point: (i32, i32)) -> u32 {
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let pt = POINTL { x: point.0, y: point.1 };
        match unsafe { self.target.DragOver(MODIFIERKEYS_FLAGS(keys), pt, &mut effect) } {
            Ok(()) => effect.0,
            Err(_) => 0,
        }
    }

    /// Drops the files with the keys of the last move (`keys`, the buttons released): the item
    /// moves, copies or links them (after a right-button drag, it asks which). True when the item
    /// took the drop.
    pub fn finish(mut self, keys: u32, point: (i32, i32)) -> bool {
        self.done = true;
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let pt = POINTL { x: point.0, y: point.1 };
        // A folder answers no effect after a move: it moved the files itself (an optimized move,
        // so the source has nothing to delete).
        unsafe {
            self.target
                .Drop(&self.data, MODIFIERKEYS_FLAGS(keys & !BUTTONS), pt, &mut effect)
        }
        .is_ok()
    }
}

impl Drop for HeldDrop {
    fn drop(&mut self) {
        if !self.done {
            let _ = unsafe { self.target.DragLeave() };
        }
    }
}

/// Drops `paths` on the shell item `target` (DragEnter, then Drop), as Explorer does when files
/// are dropped on a shortcut or program: the item's drop handler starts it with the files. False
/// when the item takes no files (its DragEnter answers DROPEFFECT_NONE) or the shell refused.
pub fn drop_files_on(target: &str, paths: &[String], point: (i32, i32)) -> bool {
    if paths.is_empty() {
        return false;
    }
    let Some(data) = data_object_of(paths) else {
        return false;
    };
    let Some(drop) = drop_target_of(target) else {
        return false;
    };
    let pt = POINTL { x: point.0, y: point.1 };
    let all: DROPEFFECT = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    unsafe {
        let mut effect = all;
        // With the left button held (MK_LBUTTON), as during a drag.
        if drop.DragEnter(&data, MK_LBUTTON, pt, &mut effect).is_err() || effect.0 == 0 {
            let _ = drop.DragLeave();
            return false;
        }
        let mut effect = all;
        // The button released.
        drop.Drop(&data, MODIFIERKEYS_FLAGS(0), pt, &mut effect).is_ok() && effect.0 != 0
    }
}
