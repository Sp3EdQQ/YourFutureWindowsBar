//! Port of `src/native/drop-target.ts`: files dropped on a taskbar button, handed over as Explorer
//! does: the shell's own drop target of the pinned item (the .lnk, the program or
//! shell:AppsFolder\<AUMID>) gets a data object of the files through IDropTarget, so the app
//! starts with them exactly as when they are dropped on that shortcut in Explorer (arguments,
//! working folder, packaged-app activation included).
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
