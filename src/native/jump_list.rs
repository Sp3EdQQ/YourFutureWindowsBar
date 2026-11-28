//! Port of `src/native/jump-list.ts`: an app's jump list, read from the same shell objects
//! Explorer's taskbar builds it from:
//!  - the AppUserModelID through IApplicationResolver (what Explorer asks for a window or a pinned
//!    shortcut), so default IDs ("{6D809377-…}\App\app.exe") match the ones Windows stores under;
//!  - pinned / recent / frequent items from IAutomaticDestinationList (the AutomaticDestinations
//!    store);
//!  - the app's own categories and tasks from IInternalCustomDestinationList (the
//!    CustomDestinations store that ICustomDestinationList writes).
//!
//! The automatic and internal custom lists are the shell's undocumented interfaces (the IIDs
//! Windows 10/11 answer to), called through their vtables; items open through their shell context
//! menu's default verb and are pinned or unpinned with IAutomaticDestinationList::PinItem.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMINVOKECOMMANDINFO, IContextMenu, IShellItem, IShellLinkW, SHCreateItemFromParsingName,
    SHLoadIndirectString, SIGDN, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuDefaultItem, SW_SHOWNORMAL};
use windows::core::{GUID, HSTRING, IUnknown, Interface, PCSTR, PCWSTR, PWSTR};

use super::registry::read_user_dword;
use super::shell_icon::Rgba;

const CLSID_APPLICATION_RESOLVER: GUID = GUID::from_u128(0x660B90C8_73A9_4B58_8CAE_355B7F55341B);
const IID_IAPPLICATION_RESOLVER8: GUID = GUID::from_u128(0xDE25675A_72DE_44B4_9373_05170450C140);
const CLSID_AUTOMATIC_DESTINATION_LIST: GUID = GUID::from_u128(0xF0AE1542_F497_484B_A175_A20DB09144BA);
const IID_IAUTOMATIC_DESTINATION_LIST: GUID = GUID::from_u128(0xE9C5EF8D_FD41_4F72_BA87_EB03BAD5817C);
const CLSID_DESTINATION_LIST: GUID = GUID::from_u128(0x77F10CF0_3DB5_4966_B520_B7C54FD35ED6);
const IID_IINTERNAL_CUSTOM_DESTINATION_LIST: GUID = GUID::from_u128(0x507101CD_F6AD_46C8_8E20_EEB9E6BAC47F);
const IID_IOBJECT_ARRAY: GUID = GUID::from_u128(0x92CA9DCD_5622_4BBA_A805_5E9F541BD8C9);
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9),
    pid: 2,
};
const PKEY_IS_DEST_LIST_SEPARATOR: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 6,
};

/// The function in slot `index` of a COM object's vtable.
unsafe fn slot<F: Copy>(obj: *mut c_void, index: usize) -> F {
    unsafe {
        let vtbl = *(obj as *const *const usize);
        std::mem::transmute_copy(&*vtbl.add(index))
    }
}

/// Creates an object of an undocumented class and asks it for `iid`; the interface comes back as
/// an IUnknown (released when dropped) whose raw pointer is the asked interface.
fn create(clsid: &GUID, iid: &GUID) -> Option<IUnknown> {
    unsafe {
        let unknown: IUnknown = CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut out: *mut c_void = std::ptr::null_mut();
        unknown.query(iid, &mut out).ok().ok()?;
        (!out.is_null()).then(|| IUnknown::from_raw(out))
    }
}

/// A task-allocated string, freed.
unsafe fn take_wide(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
    s
}

/// "@shell32.dll,-1234" / "@{Package?ms-resource://…}" resolved as the shell shows it.
fn indirect(text: &str) -> String {
    if !text.starts_with('@') {
        return text.to_string();
    }
    let mut out = [0u16; 512];
    match unsafe { SHLoadIndirectString(&HSTRING::from(text), &mut out, None) } {
        Ok(()) => String::from_utf16_lossy(&out[..out.iter().position(|&c| c == 0).unwrap_or(out.len())]),
        Err(_) => text.to_string(),
    }
}

fn resolver() -> Option<IUnknown> {
    thread_local! { static R: std::cell::OnceCell<Option<IUnknown>> = const { std::cell::OnceCell::new() }; }
    R.with(|r| {
        r.get_or_init(|| create(&CLSID_APPLICATION_RESOLVER, &IID_IAPPLICATION_RESOLVER8))
            .clone()
    })
}

/// The AppUserModelID Explorer files a window's jump list under (explicit or the default one).
pub fn app_id_for_window(hwnd: HWND) -> String {
    let Some(r) = resolver() else { return String::new() };
    type F = unsafe extern "system" fn(*mut c_void, HWND, *mut PWSTR, *mut i32, *mut i32, *mut i32) -> i32;
    unsafe {
        let (mut out, mut a, mut b, mut c) = (PWSTR::null(), 0, 0, 0);
        // IApplicationResolver::GetAppIDForWindow: slot 5.
        let f: F = slot(r.as_raw(), 5);
        if f(r.as_raw(), hwnd, &mut out, &mut a, &mut b, &mut c) == 0 {
            take_wide(out)
        } else {
            String::new()
        }
    }
}

/// The AppUserModelID of a shortcut (a pinned .lnk), as the taskbar resolves it.
pub fn app_id_for_shortcut(path: &str) -> String {
    let Some(r) = resolver() else { return String::new() };
    let Ok(item) = (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(path), None) }) else {
        return String::new();
    };
    type F = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut PWSTR) -> i32;
    unsafe {
        let mut out = PWSTR::null();
        // IApplicationResolver::GetAppIDForShortcut: slot 3.
        let f: F = slot(r.as_raw(), 3);
        if f(r.as_raw(), item.as_raw(), &mut out) == 0 {
            take_wide(out)
        } else {
            String::new()
        }
    }
}

/// The default AppUserModelID of a program that is not running and has no shortcut to ask the
/// resolver about: its path, with the known-folder prefix written as the folder's GUID.
pub fn default_app_id_for_program(path: &str) -> String {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let root = env("SystemRoot");
    let folders = [
        ("{6D809377-6AF0-444B-8957-A3773F02200E}", {
            let w = env("ProgramW6432");
            if w.is_empty() { env("ProgramFiles") } else { w }
        }),
        ("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", env("ProgramFiles(x86)")),
        (
            "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}",
            if root.is_empty() {
                String::new()
            } else {
                format!("{root}\\System32")
            },
        ),
        (
            "{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}",
            if root.is_empty() {
                String::new()
            } else {
                format!("{root}\\SysWOW64")
            },
        ),
        ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}", root.clone()),
    ];
    let lower = path.to_lowercase();
    for (id, dir) in folders {
        if !dir.is_empty() && lower.starts_with(&format!("{}\\", dir.to_lowercase())) {
            return format!("{id}{}", &path[dir.len()..]);
        }
    }
    path.to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpKind {
    Pinned,
    Recent,
    Frequent,
    Custom,
    Tasks,
}

/// One entry: an item of the store, the object it came from, and what opening or pinning needs.
#[derive(Clone)]
pub struct JumpItem {
    pub label: String,
    /// What the shell draws its icon from: a file path, the link's icon file or its target.
    pub icon_path: String,
    /// The link's own icon resource, drawn instead when set.
    pub icon_index: Option<i32>,
    /// In the list's pinned category.
    pub pinned: bool,
    /// Only items the automatic list can hold are pinnable (files, folders, links).
    pub pinnable: bool,
    obj: IUnknown,
    auto: Option<IUnknown>,
}

#[derive(Clone)]
pub struct JumpCategory {
    pub kind: JumpKind,
    /// The app's own name for a custom category; "" for the shell's own categories.
    pub title: String,
    pub items: Vec<JumpItem>,
}

struct Destination {
    obj: IUnknown,
    label: String,
    icon_path: String,
    icon_index: Option<i32>,
    /// Identity for de-duplication against the pinned list: parsing name or link target + args.
    id: String,
    separator: bool,
}

fn wide_buf(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
}

fn describe(obj: IUnknown) -> Option<Destination> {
    unsafe {
        if let Ok(item) = obj.cast::<IShellItem>() {
            let label = item
                .GetDisplayName(SIGDN_NORMALDISPLAY)
                .map(|p| take_wide(p))
                .unwrap_or_default();
            let parsing = item
                .GetDisplayName(SIGDN(0x8002_8000u32 as i32))
                .map(|p| take_wide(p))
                .unwrap_or_default();
            return Some(Destination {
                obj,
                label,
                id: parsing.to_lowercase(),
                icon_path: parsing,
                icon_index: None,
                separator: false,
            });
        }
        let link = obj.cast::<IShellLinkW>().ok()?;
        let (mut title, mut separator) = (String::new(), false);
        if let Ok(store) = link.cast::<IPropertyStore>() {
            if let Ok(v) = store.GetValue(&PKEY_TITLE)
                && v.as_raw().Anonymous.Anonymous.vt == 31
            {
                title = v.to_string();
            }
            if let Ok(v) = store.GetValue(&PKEY_IS_DEST_LIST_SEPARATOR)
                && v.as_raw().Anonymous.Anonymous.vt == 11
            {
                separator = v.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0;
            }
        }
        let mut target = [0u16; 520];
        let _ = link.GetPath(&mut target, std::ptr::null_mut(), 0);
        let mut args = [0u16; 2048];
        let _ = link.GetArguments(&mut args);
        let mut icon = [0u16; 520];
        let mut index = 0i32;
        let _ = link.GetIconLocation(&mut icon, &mut index);
        let path = wide_buf(&target);
        let icon_file = wide_buf(&icon);
        let label = {
            let t = indirect(&title);
            if t.is_empty() {
                path.rsplit('\\').next().unwrap_or("").to_string()
            } else {
                t
            }
        };
        Some(Destination {
            obj,
            label,
            icon_path: if icon_file.is_empty() {
                path.clone()
            } else {
                icon_file.clone()
            },
            icon_index: (!icon_file.is_empty()).then_some(index),
            id: format!("{path}|{}", wide_buf(&args)).to_lowercase(),
            separator,
        })
    }
}

/// The named, non-separator destinations of an IObjectArray (raw pointer, released here).
fn destinations(array: IUnknown) -> Vec<Destination> {
    type Count = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
    type GetAt = unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> i32;
    let mut list = Vec::new();
    unsafe {
        let raw = array.as_raw();
        let mut count = 0u32;
        // IObjectArray: GetCount slot 3, GetAt slot 4.
        let get_count: Count = slot(raw, 3);
        get_count(raw, &mut count);
        let get_at: GetAt = slot(raw, 4);
        for i in 0..count {
            let mut out: *mut c_void = std::ptr::null_mut();
            if get_at(raw, i, &IUnknown::IID, &mut out) != 0 || out.is_null() {
                continue;
            }
            if let Some(d) = describe(IUnknown::from_raw(out))
                && !d.separator
                && !d.label.is_empty()
            {
                list.push(d);
            }
        }
    }
    list
}

impl JumpItem {
    /// Opens the destination as the jump list does: its shell context menu's default verb.
    pub fn open(&self) {
        unsafe {
            let menu: Option<IContextMenu> = match self.obj.cast::<IShellItem>() {
                Ok(item) => item.BindToHandler(None, &BHID_SFUIObject).ok(),
                Err(_) => self.obj.cast::<IContextMenu>().ok(),
            };
            let Some(menu) = menu else { return };
            let Ok(hmenu) = CreatePopupMenu() else { return };
            // CMF_DEFAULTONLY: just the verb a double-click runs.
            if menu.QueryContextMenu(hmenu, 0, 1, 0x7fff, 1).is_ok() {
                let id = GetMenuDefaultItem(hmenu, 0, Default::default());
                let open = c"open";
                // lpVerb: the default item's offset (MAKEINTRESOURCE), else the "open" verb by name.
                let verb = if id != u32::MAX && id >= 1 {
                    PCSTR((id - 1) as usize as *const u8)
                } else {
                    PCSTR(open.as_ptr() as *const u8)
                };
                let info = CMINVOKECOMMANDINFO {
                    cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                    lpVerb: verb,
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                let _ = menu.InvokeCommand(&info);
            }
            let _ = DestroyMenu(hmenu);
        }
    }

    /// Pins it to the list's pinned category, or unpins it (IAutomaticDestinationList::PinItem).
    pub fn toggle_pin(&self) {
        let Some(auto) = &self.auto else { return };
        type F = unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> i32;
        unsafe {
            // Slot 7: -1 appends to the pinned list, -2 unpins.
            let f: F = slot(auto.as_raw(), 7);
            f(auto.as_raw(), self.obj.as_raw(), if self.pinned { -2 } else { -1 });
        }
    }
}

const TRACK_DOCS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";

/// The jump list Explorer would show for an app: pinned first, then the app's categories in its
/// order (custom ones, the known Recent/Frequent one, tasks); apps without a custom list get the
/// default Recent category. Recent/frequent items obey "Show recently opened items…"
/// (Start_TrackDocs) and JumpListItems_Maximum, and skip what is already pinned.
pub fn read_jump_list(app_id: &str) -> Vec<JumpCategory> {
    if app_id.is_empty() {
        return Vec::new();
    }
    let id = HSTRING::from(app_id);
    let auto = create(&CLSID_AUTOMATIC_DESTINATION_LIST, &IID_IAUTOMATIC_DESTINATION_LIST);
    let custom = create(&CLSID_DESTINATION_LIST, &IID_IINTERNAL_CUSTOM_DESTINATION_LIST);
    type Init = unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, PCWSTR) -> i32;
    // IAutomaticDestinationList::Initialize: slot 3.
    let auto_ready = auto.as_ref().is_some_and(|a| unsafe {
        let f: Init = slot(a.as_raw(), 3);
        f(a.as_raw(), PCWSTR(id.as_ptr()), PCWSTR::null(), PCWSTR::null()) == 0
    });
    let track_docs = read_user_dword(TRACK_DOCS, "Start_TrackDocs") != Some(0);
    let max = match read_user_dword(TRACK_DOCS, "JumpListItems_Maximum") {
        Some(0) | None => 10,
        Some(n) => n as usize,
    };
    // IAutomaticDestinationList::GetList (slot 5): 0 pinned, 1 recent, 2 frequent; flag 1 drops unnamed.
    let auto_list = |kind: i32, count: i32| -> Vec<Destination> {
        let Some(a) = auto.as_ref().filter(|_| auto_ready) else {
            return Vec::new();
        };
        type GetList = unsafe extern "system" fn(*mut c_void, i32, i32, i32, *const GUID, *mut *mut c_void) -> i32;
        unsafe {
            let f: GetList = slot(a.as_raw(), 5);
            let mut out: *mut c_void = std::ptr::null_mut();
            if f(a.as_raw(), kind, count, 1, &IID_IOBJECT_ARRAY, &mut out) != 0 || out.is_null() {
                return Vec::new();
            }
            destinations(IUnknown::from_raw(out))
        }
    };
    let pinned_list = auto_list(0, 100);
    let pinned_ids: Vec<String> = pinned_list.iter().map(|d| d.id.clone()).collect();
    let to_item = |d: Destination, pinnable: bool| JumpItem {
        pinned: pinned_ids.contains(&d.id),
        pinnable: pinnable && auto_ready,
        label: d.label,
        icon_path: d.icon_path,
        icon_index: d.icon_index,
        obj: d.obj,
        auto: auto.clone(),
    };
    let unpinned = |list: Vec<Destination>| -> Vec<Destination> {
        list.into_iter()
            .filter(|d| !pinned_ids.contains(&d.id))
            .take(max)
            .collect()
    };
    let mut categories = Vec::new();
    if !pinned_list.is_empty() {
        categories.push(JumpCategory {
            kind: JumpKind::Pinned,
            title: String::new(),
            items: pinned_list.into_iter().map(|d| to_item(d, true)).collect(),
        });
    }
    let mut custom_count = 0u32;
    if let Some(c) = &custom {
        type SetId = unsafe extern "system" fn(*mut c_void, PCWSTR) -> i32;
        type CountF = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
        unsafe {
            // IInternalCustomDestinationList: SetApplicationID slot 4, GetCategoryCount slot 6.
            let set: SetId = slot(c.as_raw(), 4);
            let count: CountF = slot(c.as_raw(), 6);
            if set(c.as_raw(), PCWSTR(id.as_ptr())) == 0 && count(c.as_raw(), &mut custom_count) != 0 {
                custom_count = 0;
            }
        }
    }
    let extra = max as i32 + categories.first().map_or(0, |c| c.items.len() as i32);
    for i in 0..custom_count {
        let Some(c) = &custom else { break };
        // APPDESTCATEGORY: type at 0 (0 custom, 1 known, 2 tasks), name / known subtype at 8.
        let mut cat = [0u8; 64];
        type GetCat = unsafe extern "system" fn(*mut c_void, u32, u32, *mut u8) -> i32;
        type Enum = unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> i32;
        let ok = unsafe {
            // GetCategory (slot 7) with GETCATFLAG_DEFAULT.
            let f: GetCat = slot(c.as_raw(), 7);
            f(c.as_raw(), i, 1, cat.as_mut_ptr()) == 0
        };
        if !ok {
            continue;
        }
        let kind = i32::from_le_bytes(cat[0..4].try_into().unwrap_or_default());
        if kind == 1 {
            if !track_docs {
                continue;
            }
            // KDC_FREQUENT = 1, KDC_RECENT = 2.
            let frequent = i32::from_le_bytes(cat[8..12].try_into().unwrap_or_default()) == 1;
            let items = unpinned(auto_list(if frequent { 2 } else { 1 }, extra));
            if !items.is_empty() {
                categories.push(JumpCategory {
                    kind: if frequent { JumpKind::Frequent } else { JumpKind::Recent },
                    title: String::new(),
                    items: items.into_iter().map(|d| to_item(d, true)).collect(),
                });
            }
            continue;
        }
        let mut title = String::new();
        if kind == 0 {
            let name = usize::from_le_bytes(cat[8..16].try_into().unwrap_or_default()) as *mut u16;
            if !name.is_null() {
                title = indirect(&unsafe { take_wide(PWSTR(name)) });
            }
        }
        let list = unsafe {
            // EnumerateCategoryDestinations: slot 9.
            let f: Enum = slot(c.as_raw(), 9);
            let mut out: *mut c_void = std::ptr::null_mut();
            if f(c.as_raw(), i, &IID_IOBJECT_ARRAY, &mut out) != 0 || out.is_null() {
                continue;
            }
            destinations(IUnknown::from_raw(out))
        };
        let tasks = kind == 2;
        let items: Vec<JumpItem> = list
            .into_iter()
            .filter(|d| tasks || !pinned_ids.contains(&d.id))
            .map(|d| to_item(d, !tasks))
            .collect();
        if !items.is_empty() {
            categories.push(JumpCategory {
                kind: if tasks { JumpKind::Tasks } else { JumpKind::Custom },
                title,
                items,
            });
        }
    }
    // No custom list: the shell's default jump list is the Recent category.
    if custom_count == 0 && track_docs {
        let items = unpinned(auto_list(1, extra));
        if !items.is_empty() {
            categories.push(JumpCategory {
                kind: JumpKind::Recent,
                title: String::new(),
                items: items.into_iter().map(|d| to_item(d, true)).collect(),
            });
        }
    }
    // The taskbar draws the tasks last whatever the order the app committed its list in.
    let (tasks, mut rest): (Vec<_>, Vec<_>) = categories.into_iter().partition(|c| c.kind == JumpKind::Tasks);
    rest.extend(tasks);
    rest
}

/// A link destination's own icon at `size` physical px: the icon resource its IconLocation names
/// (Chrome's site favicons, Terminal's profile icons), as the jump list draws it.
pub fn link_icon_pixels(file: &str, index: i32, size: u32) -> Option<Rgba> {
    super::shell_icon::extracted_icon(file, index, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ids_use_known_folders() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert_eq!(
            default_app_id_for_program(&format!(r"{root}\System32\notepad.exe")),
            r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe"
        );
        assert_eq!(default_app_id_for_program(r"D:\Games\game.exe"), r"D:\Games\game.exe");
    }

    /// The real jump list of Explorer (needs a Windows session).
    #[test]
    #[ignore]
    fn reads_explorer_jump_list() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        for c in read_jump_list("Microsoft.Windows.Explorer") {
            eprintln!(
                "{:?} {:?}: {}",
                c.kind,
                c.title,
                c.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(", ")
            );
        }
    }
}
