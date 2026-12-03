//! The system Open and Save dialogs (IFileOpenDialog, IFileSaveDialog): what Tarve's
//! `app.openFileDialog` gave the widget settings' file options, and the backup's file. The Open
//! dialog also picks folders (the folder stack's folder).

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileOpenDialog, FileSaveDialog, IFileDialog,
    IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
};
use windows::core::{HSTRING, PCWSTR};

/// Asks for one file: `title` on the dialog, `filters` as (name, extensions without dots).
/// None when cancelled. Modal to `owner`; the UI thread's windows keep painting meanwhile.
pub fn open_file_dialog(owner: Option<HWND>, title: &str, filters: &[(String, Vec<String>)]) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let title = HSTRING::from(title);
        let _ = dialog.SetTitle(&title);
        set_filters(&dialog, filters);
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        dialog.Show(owner.unwrap_or_default()).ok()?;
        result(&dialog)
    }
}

/// Asks for a folder (FOS_PICKFOLDERS): `title` on the dialog, opening in `start` when it names a
/// folder. None when cancelled. Modal to `owner`, as `open_file_dialog`.
pub fn pick_folder_dialog(owner: Option<HWND>, title: &str, start: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, IShellItem, SHCreateItemFromParsingName};
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetTitle(&HSTRING::from(title));
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        let start = start.trim();
        if !start.is_empty() {
            let folder: windows::core::Result<IShellItem> = SHCreateItemFromParsingName(&HSTRING::from(start), None);
            if let Ok(folder) = folder {
                let _ = dialog.SetFolder(&folder);
            }
        }
        dialog.Show(owner.unwrap_or_default()).ok()?;
        result(&dialog)
    }
}

/// Asks where to save a file: `name` proposed, `filters` as in `open_file_dialog` (the first
/// filter's first extension is added when the name has none). Asks before overwriting.
pub fn save_file_dialog(
    owner: Option<HWND>,
    title: &str,
    name: &str,
    filters: &[(String, Vec<String>)],
) -> Option<String> {
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetTitle(&HSTRING::from(title));
        let _ = dialog.SetFileName(&HSTRING::from(name));
        set_filters(&dialog, filters);
        if let Some(ext) = filters.first().and_then(|(_, e)| e.first()) {
            let _ = dialog.SetDefaultExtension(&HSTRING::from(ext.trim_start_matches('.')));
        }
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);
        }
        dialog.Show(owner.unwrap_or_default()).ok()?;
        result(&dialog)
    }
}

/// The file types list: (name, extensions without dots).
unsafe fn set_filters(dialog: &IFileDialog, filters: &[(String, Vec<String>)]) {
    // The strings live until the dialog has copied them.
    let names: Vec<HSTRING> = filters.iter().map(|(n, _)| HSTRING::from(n.as_str())).collect();
    let specs: Vec<HSTRING> = filters
        .iter()
        .map(|(_, ext)| {
            HSTRING::from(
                ext.iter()
                    .map(|e| format!("*.{}", e.trim_start_matches('.')))
                    .collect::<Vec<_>>()
                    .join(";"),
            )
        })
        .collect();
    let types: Vec<COMDLG_FILTERSPEC> = names
        .iter()
        .zip(&specs)
        .map(|(n, s)| COMDLG_FILTERSPEC {
            pszName: PCWSTR(n.as_ptr()),
            pszSpec: PCWSTR(s.as_ptr()),
        })
        .collect();
    if !types.is_empty() {
        let _ = unsafe { dialog.SetFileTypes(&types) };
    }
}

/// The chosen file's path.
unsafe fn result(dialog: &IFileDialog) -> Option<String> {
    unsafe {
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}
