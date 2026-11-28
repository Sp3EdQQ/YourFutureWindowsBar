//! Port of `src/native/actions-native.ts`: the native side of the "actions" widgets, each through
//! the API the Windows shell itself uses: the display brightness IOCTL (laptop panels) or DDC/CI
//! (external monitors), the Personalize registry values plus the "ImmersiveColorSet" broadcast
//! (Settings > Colors), ITipInvocation (the taskbar's touch keyboard button), SHQueryRecycleBin /
//! SHEmptyRecycleBin (Explorer) and IDesktopWallpaper (Settings > Background).

use std::ffi::c_void;

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives,
    OPEN_EXISTING,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW};
use windows::Win32::UI::Shell::{
    DSD_FORWARD, DesktopWallpaper, IDesktopWallpaper, SHEmptyRecycleBinW, SHQUERYRBINFO, SHQueryRecycleBinW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR, interface};

use super::shell_item::known_folder_path;

// ---------------------------------------------------------------- brightness

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrightnessSource {
    Panel,
    Ddc,
}

/// AC power: the panel IOCTL keeps one level for AC and one for battery.
fn on_ac() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_err() || status.ACLineStatus != 0
}

const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x230494;
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x230498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x23049c;
const DISPLAYPOLICY_AC: u8 = 1;
const DISPLAYPOLICY_DC: u8 = 2;

/// The built-in panel's brightness device (\\.\LCD), opened per call.
fn with_panel<T>(f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from("\\\\.\\LCD"),
            0xc000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE::default(),
        )
    }
    .ok()
    .filter(|h| !h.is_invalid() && !h.0.is_null())?;
    let result = f(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn io(handle: HANDLE, code: u32, input: Option<&[u8]>, output: Option<&mut [u8]>) -> Option<u32> {
    let mut size = 0u32;
    let (in_ptr, in_len) = input.map_or((None, 0), |b| (Some(b.as_ptr() as *const c_void), b.len() as u32));
    let (out_ptr, out_len) = match output {
        Some(b) => (Some(b.as_mut_ptr() as *mut c_void), b.len() as u32),
        None => (None, 0),
    };
    unsafe { DeviceIoControl(handle, code, in_ptr, in_len, out_ptr, out_len, Some(&mut size), None) }
        .ok()
        .map(|_| size)
}

fn panel_levels(handle: HANDLE) -> Vec<u8> {
    let mut levels = [0u8; 256];
    match io(handle, IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS, None, Some(&mut levels)) {
        Some(n) => {
            let mut v = levels[..(n as usize).min(256)].to_vec();
            v.sort_unstable();
            v
        }
        None => Vec::new(),
    }
}

fn read_panel() -> Option<u32> {
    with_panel(|handle| {
        // DISPLAY_BRIGHTNESS: ucDisplayPolicy, ucACBrightness, ucDCBrightness.
        let mut value = [0u8; 3];
        io(handle, IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS, None, Some(&mut value))?;
        Some(if on_ac() { value[1] } else { value[2] } as u32)
    })
}

/// The supported level nearest `level` (the first of equals), or `level` when none are listed.
fn snap(levels: &[u8], level: u32) -> u8 {
    let Some(&first) = levels.first() else {
        return level.min(255) as u8;
    };
    let dist = |l: u8| (l as i64 - level as i64).abs();
    levels
        .iter()
        .copied()
        .fold(first, |best, l| if dist(l) < dist(best) { l } else { best })
}

fn set_panel(level: u32) -> bool {
    with_panel(|handle| {
        let target = snap(&panel_levels(handle), level);
        let ac = on_ac();
        let value = [
            if ac { DISPLAYPOLICY_AC } else { DISPLAYPOLICY_DC },
            if ac { target } else { 0 },
            if ac { 0 } else { target },
        ];
        io(handle, IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS, Some(&value), None).map(|_| true)
    })
    .unwrap_or(false)
}

/// The DDC/CI monitors of the primary display.
fn with_ddc<T>(f: impl FnOnce(&[PHYSICAL_MONITOR]) -> Option<T>) -> Option<T> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if monitor.is_invalid() {
            return None;
        }
        let mut count = 0u32;
        GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).ok()?;
        if count == 0 {
            return None;
        }
        let mut list = vec![PHYSICAL_MONITOR::default(); count as usize];
        GetPhysicalMonitorsFromHMONITOR(monitor, &mut list).ok()?;
        let result = f(&list);
        let _ = DestroyPhysicalMonitors(&list);
        result
    }
}

struct DdcRange {
    min: u32,
    current: u32,
    max: u32,
}

fn ddc_range(handle: HANDLE) -> Option<DdcRange> {
    let (mut min, mut current, mut max) = (0u32, 0u32, 0u32);
    if unsafe { GetMonitorBrightness(handle, &mut min, &mut current, &mut max) } == 0 || max <= min {
        return None;
    }
    Some(DdcRange { min, current, max })
}

fn read_ddc() -> Option<u32> {
    with_ddc(|monitors| {
        monitors.iter().find_map(|m| {
            ddc_range(m.hPhysicalMonitor)
                .map(|r| crate::util::js_round((r.current - r.min) as f64 / (r.max - r.min) as f64 * 100.0) as u32)
        })
    })
}

fn set_ddc(level: u32) -> bool {
    with_ddc(|monitors| {
        let mut ok = false;
        for m in monitors {
            if let Some(r) = ddc_range(m.hPhysicalMonitor) {
                let value = crate::util::js_round(r.min as f64 + level as f64 / 100.0 * (r.max - r.min) as f64);
                if unsafe { SetMonitorBrightness(m.hPhysicalMonitor, value as u32) } != 0 {
                    ok = true;
                }
            }
        }
        Some(ok)
    })
    .unwrap_or(false)
}

/// Brightness (0..100) of the built-in panel, else of the primary DDC/CI monitor; None when
/// neither answers. DDC/CI talks over I2C (tens of ms): call it off the UI thread.
pub fn read_brightness() -> Option<(BrightnessSource, u32)> {
    if let Some(level) = read_panel() {
        return Some((BrightnessSource::Panel, level));
    }
    read_ddc().map(|level| (BrightnessSource::Ddc, level))
}

pub fn set_brightness(source: BrightnessSource, level: f64) -> bool {
    let value = crate::util::js_round(level.clamp(0.0, 100.0)) as u32;
    match source {
        BrightnessSource::Panel => set_panel(value),
        BrightnessSource::Ddc => set_ddc(value),
    }
}

// ---------------------------------------------------------------- light / dark theme

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

fn reg_dword(name: &str) -> Option<u32> {
    let mut data = 0u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(PERSONALIZE),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    } == ERROR_SUCCESS;
    ok.then_some(data)
}

/// Whether apps and Windows (taskbar, Start) use the light theme.
pub fn read_theme() -> (bool, bool) {
    (
        reg_dword("AppsUseLightTheme").unwrap_or(1) != 0,
        reg_dword("SystemUsesLightTheme").unwrap_or(0) != 0,
    )
}

/// Settings > Personalization > Colors "Wybierz tryb": both Personalize values, then the
/// WM_SETTINGCHANGE "ImmersiveColorSet" broadcast that makes the shell and apps repaint.
/// The broadcast waits on every top-level window (200 ms each at most): call it off the UI thread.
pub fn set_light_theme(light: bool) -> bool {
    let value = u32::from(light);
    let mut ok = true;
    for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(PERSONALIZE),
                &HSTRING::from(name),
                REG_DWORD.0,
                Some(&value as *const u32 as *const c_void),
                4,
            )
        };
        if r != ERROR_SUCCESS {
            ok = false;
        }
    }
    let area = HSTRING::from("ImmersiveColorSet");
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(area.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            200,
            Some(&mut result),
        );
    }
    ok
}

// ---------------------------------------------------------------- touch keyboard

const CLSID_UIHOST_NO_LAUNCH: GUID = GUID::from_u128(0x4ce576fa_83dc_4f88_951c_9d0782b4e376);

/// The touch keyboard server's toggle (TabTip's COM interface, not in the SDK headers).
#[interface("37C994E7-432B-4834-A2F7-DCE1F13B834B")]
unsafe trait ITipInvocation: IUnknown {
    fn toggle(&self, hwnd: HWND) -> HRESULT;
}

/// The taskbar's touch keyboard button: ITipInvocation::Toggle(desktop window) on the running
/// TabTip server. False when the server is not running (the caller starts TabTip.exe and retries).
pub fn toggle_touch_keyboard() -> bool {
    unsafe {
        let Ok(tip) = CoCreateInstance::<_, ITipInvocation>(&CLSID_UIHOST_NO_LAUNCH, None, CLSCTX_LOCAL_SERVER) else {
            return false;
        };
        tip.toggle(GetDesktopWindow()).is_ok()
    }
}

// ---------------------------------------------------------------- recycle bin

/// Items and bytes in the Recycle Bin of every drive (SHQueryRecycleBinW, as Explorer). It walks
/// every item (66 ms with ~1000): call it off the UI thread.
pub fn recycle_bin_info() -> Option<(f64, f64)> {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some((info.i64NumItems as f64, info.i64Size as f64))
}

/// Roots of the fixed drives ("C:\"), the ones that keep a Recycle Bin folder.
pub fn fixed_drives() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|root| unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) } == 3) // DRIVE_FIXED
        .collect()
}

/// "Opróżnij Kosz": with Explorer's confirmation, progress and sound (flags 0).
pub fn empty_recycle_bin() -> bool {
    unsafe { SHEmptyRecycleBinW(HWND::default(), PCWSTR::null(), 0) }.is_ok()
}

/// SHFileOperation's list of paths: each ended by a NUL, the list by one more.
pub fn double_null_list(paths: &[String]) -> Vec<u16> {
    let mut list: Vec<u16> = Vec::new();
    for p in paths.iter().filter(|p| !p.is_empty()) {
        list.extend(p.encode_utf16());
        list.push(0);
    }
    list.push(0);
    list
}

/// Files dropped on the Recycle Bin: moved into it with undo (FO_DELETE with FOF_ALLOWUNDO), with
/// Explorer's own confirmation, progress and warning for files too big for the bin, as
/// opentaskbar's RecycleBin.Delete. Blocks while those dialogs are up: run it off the UI thread.
/// False when it failed or was cancelled.
pub fn recycle_files(paths: &[String]) -> bool {
    use windows::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    if paths.iter().all(|p| p.is_empty()) {
        return false;
    }
    let from = double_null_list(paths);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_WANTNUKEWARNING.0) as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut op) };
    if result != 0 {
        elog!("[recycle] SHFileOperation failed: {result:#x}");
    }
    result == 0 && !op.fAnyOperationsAborted.as_bool()
}

// ---------------------------------------------------------------- wallpaper

/// Runs `f` on a fresh IDesktopWallpaper, released right after. The original kept one object for
/// the process; kept alive until process teardown it left the dock unable to exit (the process
/// hung with one thread in a kernel wait), and the reads only come with wallpaper changes.
fn with_wallpaper<T>(f: impl FnOnce(&IDesktopWallpaper) -> Option<T>) -> Option<T> {
    let w = unsafe { CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) }.ok()?;
    f(&w)
}

/// A CoTaskMem string: read, then freed.
fn take_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
    s
}

/// The current wallpaper file (the first monitor's when they differ) and whether a slideshow runs.
pub fn read_wallpaper() -> Option<(String, bool)> {
    with_wallpaper(|w| unsafe {
        // GetWallpaper(NULL): S_FALSE (and no path) when the monitors differ.
        let mut path = take_string(w.GetWallpaper(PCWSTR::null()).ok()?);
        if path.is_empty()
            && let Ok(id) = w.GetMonitorDevicePathAt(0)
        {
            let monitor = take_string(id);
            if !monitor.is_empty()
                && let Ok(p) = w.GetWallpaper(&HSTRING::from(monitor))
            {
                path = take_string(p);
            }
        }
        // DSS_ENABLED 1, DSS_SLIDESHOW 2.
        let state = w.GetStatus().map_or(0, |s| s.0);
        Some((path, state & 2 != 0))
    })
}

/// Sets `path` on every monitor, as Settings > Background "Przeglądaj zdjęcia".
pub fn set_wallpaper(path: &str) -> bool {
    with_wallpaper(|w| {
        unsafe { w.SetWallpaper(PCWSTR::null(), &HSTRING::from(path)) }
            .ok()
            .map(|_| true)
    })
    .unwrap_or(false)
}

/// "Następne tło pulpitu" of the desktop menu while a slideshow runs.
pub fn next_wallpaper() -> bool {
    with_wallpaper(|w| {
        unsafe { w.AdvanceSlideshow(PCWSTR::null(), DSD_FORWARD) }
            .ok()
            .map(|_| true)
    })
    .unwrap_or(false)
}

/// The user's Pictures folder (FOLDERID_Pictures), wherever it is redirected (OneDrive).
pub fn pictures_folder() -> String {
    known_folder_path("{33E28130-4E1E-4676-835A-98395C3BC3BB}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_lists_end_with_two_nuls() {
        let list = double_null_list(&[r"C:\a.txt".into(), String::new(), r"D:\b".into()]);
        let text = String::from_utf16_lossy(&list);
        assert_eq!(text, "C:\\a.txt\0D:\\b\0\0");
        assert_eq!(double_null_list(&[]), vec![0]);
        assert!(!recycle_files(&[]));
    }

    #[test]
    fn snaps_to_supported_levels() {
        assert_eq!(snap(&[0, 25, 50, 75, 100], 60), 50);
        assert_eq!(snap(&[0, 25, 50, 75, 100], 63), 75);
        assert_eq!(snap(&[], 42), 42);
    }

    /// Reads only: nothing here changes a setting.
    #[test]
    fn reads_system_state() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let _ = read_theme();
        assert!(fixed_drives().iter().all(|d| d.len() == 3 && d.ends_with(":\\")));
        if let Some((items, bytes)) = recycle_bin_info() {
            assert!(items >= 0.0 && bytes >= 0.0);
        }
        assert!(!pictures_folder().is_empty());
        if let Some((_, level)) = read_brightness() {
            assert!(level <= 100);
        }
    }
}
