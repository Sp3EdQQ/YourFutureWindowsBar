//! HID transport for the wireless battery readers, modelled on opentaskbar's `Win32HidTransport`
//! (MIT): SetupAPI enumeration of the HID interfaces, and short sessions on one collection for the
//! vendors' battery queries.
//!
//! Safety rules the readers rely on:
//!  - enumeration opens each interface with no access rights (metadata only);
//!  - a session opens read/write only where a request/response query needs it, never exclusively
//!    (shared read/write), refuses the system mouse and keyboard collections, and is closed when
//!    dropped, right after the query;
//!  - every I/O has a timeout (50–300 ms); a request a driver never completes is cancelled and its
//!    session closed at once.
//!
//! Blocking: call from a worker.

use std::ffi::c_void;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidD_GetProductString, HidD_SetFeature, HidD_SetOutputReport, HidP_GetCaps,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_IO_PENDING: u32 = 997;
pub const ERROR_NOT_FOUND: u32 = 1168;
pub const ERROR_TIMEOUT: u32 = 1460;
const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// One HID top-level collection of a device.
#[derive(Clone, Debug, PartialEq)]
pub struct HidInterface {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
    /// The product string the device reports ("G502 X LIGHTSPEED"), "" when none.
    pub product: String,
}

/// The Win32 error of a failed call (its HRESULT's code when it wraps one).
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        hr & 0xFFFF
    } else {
        hr
    }
}

fn last_error() -> u32 {
    win32_code(&windows::core::Error::from_win32())
}

fn open(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<HANDLE, u32> {
    unsafe {
        CreateFileW(
            &HSTRING::from(path),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
            HANDLE::default(),
        )
    }
    .map_err(|e| win32_code(&e))
}

/// The top-level collection's caps (usage page, usage, report lengths).
fn caps_of(handle: HANDLE) -> Option<HIDP_CAPS> {
    unsafe {
        let mut data = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetPreparsedData(handle, &mut data).as_bool() || data.0 == 0 {
            return None;
        }
        let mut caps = HIDP_CAPS::default();
        let status = HidP_GetCaps(data, &mut caps);
        let _ = HidD_FreePreparsedData(data);
        (status.0 == HIDP_STATUS_SUCCESS).then_some(caps)
    }
}

fn product_string(handle: HANDLE) -> String {
    let mut buf = [0u16; 128];
    let ok = unsafe { HidD_GetProductString(handle, buf.as_mut_ptr() as *mut c_void, 256) }.as_bool();
    if !ok {
        return String::new();
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Every present HID collection with its ids, caps and product string. `keep` filters by
/// (vendor, product) before anything more is read.
pub fn enumerate(keep: impl Fn(u16, u16) -> bool) -> Vec<HidInterface> {
    let mut out = Vec::new();
    unsafe {
        let guid = HidD_GetHidGuid();
        let Ok(set) = SetupDiGetClassDevsW(
            Some(&guid),
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return out;
        };
        let mut index = 0;
        loop {
            let mut data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(set, None, &guid, index, &mut data).is_err() {
                break;
            }
            index += 1;
            let mut needed = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &data, None, 0, Some(&mut needed), None);
            if needed == 0 || needed > 4096 {
                continue;
            }
            // SP_DEVICE_INTERFACE_DETAIL_DATA_W: cbSize (8 on x64, the struct's size) then the path.
            let mut detail = vec![0u64; (needed as usize).div_ceil(8)];
            let head = detail.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*head).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &data, Some(head), needed, None, None).is_err() {
                continue;
            }
            let units = std::slice::from_raw_parts((detail.as_ptr() as *const u16).add(2), (needed as usize - 4) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let path = String::from_utf16_lossy(&units[..end]);
            if path.is_empty() {
                continue;
            }
            // No access rights: attributes and caps only, the device is not opened for I/O.
            let Ok(handle) = open(&path, 0, FILE_FLAGS_AND_ATTRIBUTES(0)) else {
                continue;
            };
            let mut attributes = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let interface = if HidD_GetAttributes(handle, &mut attributes).as_bool()
                && keep(attributes.VendorID, attributes.ProductID)
            {
                caps_of(handle).map(|caps| HidInterface {
                    path,
                    vendor_id: attributes.VendorID,
                    product_id: attributes.ProductID,
                    usage_page: caps.UsagePage,
                    usage: caps.Usage,
                    input_len: caps.InputReportByteLength,
                    output_len: caps.OutputReportByteLength,
                    feature_len: caps.FeatureReportByteLength,
                    product: product_string(handle),
                })
            } else {
                None
            };
            let _ = CloseHandle(handle);
            out.extend(interface);
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

/// An open HID collection, closed when dropped.
pub struct Session {
    handle: HANDLE,
    closed: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

impl Session {
    /// `feature_only`: feature reports alone are exchanged, so no access rights are asked first
    /// (read/write only when the driver wants them). Otherwise the collection is opened read/write
    /// for interrupt reports (overlapped), never for the system mouse or keyboard collection.
    pub fn open(path: &str, feature_only: bool) -> Result<Session, u32> {
        let handle = if feature_only {
            open(path, 0, FILE_FLAGS_AND_ATTRIBUTES(0))
                .or_else(|_| open(path, GENERIC_READ | GENERIC_WRITE, FILE_FLAGS_AND_ATTRIBUTES(0)))?
        } else {
            open(path, GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED)?
        };
        let session = Session { handle, closed: false };
        if !feature_only
            && let Some(caps) = caps_of(handle)
            && caps.UsagePage == 0x0001
            && matches!(caps.Usage, 0x0002 | 0x0006)
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        Ok(session)
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// One overlapped WriteFile/ReadFile bounded by `timeout_ms` (50–300). Returns the bytes moved.
    fn overlapped(&mut self, write: bool, data: &mut [u8], timeout_ms: u32) -> Result<usize, u32> {
        if self.closed {
            return Err(ERROR_TIMEOUT);
        }
        if data.is_empty() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let timeout = timeout_ms.clamp(50, 300);
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| win32_code(&e))?;
        // The kernel writes into these until the request completes: heap blocks that stay put, freed
        // only once it has (or leaked when a driver never completes it).
        let ov: &'static mut OVERLAPPED = Box::leak(Box::new(OVERLAPPED {
            hEvent: event,
            ..Default::default()
        }));
        let buf: &'static mut [u8] = Box::leak(data.to_vec().into_boxed_slice());
        let (ov_ptr, buf_ptr) = (ov as *mut OVERLAPPED, buf as *mut [u8]);
        let free = move || unsafe {
            drop(Box::from_raw(ov_ptr));
            drop(Box::from_raw(buf_ptr));
            let _ = CloseHandle(event);
        };
        let started = unsafe {
            if write {
                WriteFile(self.handle, Some(&*buf_ptr), None, Some(ov_ptr))
            } else {
                ReadFile(self.handle, Some(&mut *buf_ptr), None, Some(ov_ptr))
            }
        };
        if let Err(e) = started
            && win32_code(&e) != ERROR_IO_PENDING
        {
            free();
            return Err(win32_code(&e));
        }
        if unsafe { WaitForSingleObject(event, timeout) } != WAIT_OBJECT_0 {
            let cancelled = unsafe { CancelIoEx(self.handle, Some(ov_ptr)) };
            let not_found = cancelled.as_ref().is_err_and(|e| win32_code(e) == ERROR_NOT_FOUND);
            // Never wait without a bound: a stuck driver may never complete the cancelled request.
            if unsafe { WaitForSingleObject(event, 250) } == WAIT_OBJECT_0 || not_found {
                let mut n = 0u32;
                unsafe {
                    let _ = GetOverlappedResult(self.handle, ov_ptr, &mut n, false);
                }
                free();
            } else {
                // The request may still own the blocks: leave them, and close the session so no
                // retry issues more I/O on the wedged handle.
                self.close();
            }
            return Err(ERROR_TIMEOUT);
        }
        let mut n = 0u32;
        let done = unsafe { GetOverlappedResult(self.handle, ov_ptr, &mut n, false) };
        let result = match done {
            Ok(()) => {
                let n = (n as usize).min(data.len());
                if !write {
                    data[..n].copy_from_slice(unsafe { &(&*buf_ptr)[..n] });
                }
                Ok(n)
            }
            Err(e) => Err(win32_code(&e)),
        };
        free();
        result
    }

    pub fn write_report(&mut self, report: &[u8], timeout_ms: u32) -> Result<(), u32> {
        let mut copy = report.to_vec();
        match self.overlapped(true, &mut copy, timeout_ms)? {
            0 => Err(ERROR_INVALID_PARAMETER),
            _ => Ok(()),
        }
    }

    pub fn read_report(&mut self, dest: &mut [u8], timeout_ms: u32) -> Result<usize, u32> {
        match self.overlapped(false, dest, timeout_ms)? {
            0 => Err(ERROR_TIMEOUT),
            n => Ok(n),
        }
    }

    pub fn set_output_report(&self, report: &[u8]) -> Result<(), u32> {
        let ok = unsafe { HidD_SetOutputReport(self.handle, report.as_ptr() as *const c_void, report.len() as u32) };
        if ok.as_bool() { Ok(()) } else { Err(last_error()) }
    }

    pub fn set_feature(&self, report: &[u8]) -> Result<(), u32> {
        let ok = unsafe { HidD_SetFeature(self.handle, report.as_ptr() as *const c_void, report.len() as u32) };
        if ok.as_bool() { Ok(()) } else { Err(last_error()) }
    }

    pub fn get_feature(&self, report: &mut [u8]) -> Result<(), u32> {
        let ok = unsafe { HidD_GetFeature(self.handle, report.as_mut_ptr() as *mut c_void, report.len() as u32) };
        if ok.as_bool() { Ok(()) } else { Err(last_error()) }
    }

    /// A request on the interrupt OUT pipe (HidD_SetOutputReport when the write fails), then up to
    /// four input reports until one `valid` accepts, all within `timeout_ms` (100–300). Returns the
    /// accepted report's length in `response`.
    pub fn transact(
        &mut self,
        request: &[u8],
        response: &mut [u8],
        timeout_ms: u32,
        valid: impl Fn(&[u8]) -> bool,
    ) -> Result<usize, u32> {
        if self.closed {
            return Err(ERROR_TIMEOUT);
        }
        let timeout = timeout_ms.clamp(100, 300);
        if let Err(e) = self.write_report(request, timeout) {
            if self.closed {
                return Err(e);
            }
            self.set_output_report(request)?;
        }
        let start = std::time::Instant::now();
        for _ in 0..4 {
            if self.closed {
                return Err(ERROR_TIMEOUT);
            }
            let left = timeout as i64 - start.elapsed().as_millis() as i64;
            if left < 40 {
                break;
            }
            let n = self.read_report(response, left as u32)?;
            if valid(&response[..n]) {
                return Ok(n);
            }
        }
        Err(ERROR_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HID collections of this machine, ids and caps only (needs a Windows session).
    #[test]
    #[ignore]
    fn lists_the_collections() {
        for i in enumerate(|_, _| true) {
            eprintln!(
                "VID {:04X} PID {:04X} page {:04X} usage {:04X} in {} out {} feat {} {:?}",
                i.vendor_id, i.product_id, i.usage_page, i.usage, i.input_len, i.output_len, i.feature_len, i.product
            );
        }
    }
}
