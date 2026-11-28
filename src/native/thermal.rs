//! Port of `src/native/thermal.ts`: temperatures from the two sources Windows itself exposes
//! without a driver:
//!  - GPU: the graphics kernel through D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA), the call
//!    Task Manager's GPU page reads. Only drivers that report it fill Temperature (WDDM 2.4+).
//!  - System: the ACPI thermal zones of the "Thermal Zone Information" performance counter set,
//!    read via PDH without admin. It is the firmware's zone, not a CPU core sensor.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{HSTRING, PCSTR, PCWSTR};

type Fn1 = unsafe extern "system" fn(*mut c_void) -> i32;
type PdhOpen = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
type PdhAdd = unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
type PdhCollect = unsafe extern "system" fn(isize) -> u32;
type PdhArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;
type PdhClose = unsafe extern "system" fn(isize) -> u32;

struct Api {
    enum_adapters2: Fn1,
    query_adapter_info: Fn1,
    close_adapter: Fn1,
    pdh_open: Option<PdhOpen>,
    pdh_add: Option<PdhAdd>,
    pdh_collect: Option<PdhCollect>,
    pdh_array: Option<PdhArray>,
    pdh_close: Option<PdhClose>,
}

fn proc_addr(lib: &str, name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let module = LoadLibraryW(&HSTRING::from(lib)).ok()?;
        let c = std::ffi::CString::new(name).ok()?;
        GetProcAddress(module, PCSTR(c.as_ptr() as *const u8))
    }
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let g = |n| proc_addr("gdi32.dll", n).map(|f| std::mem::transmute::<_, Fn1>(f));
        let p = |n| proc_addr("pdh.dll", n);
        Some(Api {
            enum_adapters2: g("D3DKMTEnumAdapters2")?,
            query_adapter_info: g("D3DKMTQueryAdapterInfo")?,
            close_adapter: g("D3DKMTCloseAdapter")?,
            pdh_open: p("PdhOpenQueryW").map(|f| std::mem::transmute::<_, PdhOpen>(f)),
            pdh_add: p("PdhAddEnglishCounterW").map(|f| std::mem::transmute::<_, PdhAdd>(f)),
            pdh_collect: p("PdhCollectQueryData").map(|f| std::mem::transmute::<_, PdhCollect>(f)),
            pdh_array: p("PdhGetFormattedCounterArrayW").map(|f| std::mem::transmute::<_, PdhArray>(f)),
            pdh_close: p("PdhCloseQuery").map(|f| std::mem::transmute::<_, PdhClose>(f)),
        })
    })
    .as_ref()
}

// d3dkmthk.h (SDK 10.0.26100)
const KMTQAITYPE_ADAPTERREGISTRYINFO: u32 = 8;
const KMTQAITYPE_ADAPTERTYPE: u32 = 15;
const KMTQAITYPE_PHYSICALADAPTERCOUNT: u32 = 30;
const KMTQAITYPE_ADAPTERPERFDATA: u32 = 62;
const KMTQAITYPE_ADAPTERPERFDATA_CAPS: u32 = 63;
const ADAPTERINFO_SIZE: usize = 20;
const TYPE_RENDER: u32 = 1;
const TYPE_SOFTWARE: u32 = 4;
const TYPE_INDIRECT_DISPLAY: u32 = 64;

#[derive(Clone, Debug)]
pub struct GpuAdapter {
    pub handle: u32,
    /// "NVIDIA GeForce RTX 4070" (ADAPTERREGISTRYINFO.AdapterString).
    pub name: String,
    /// Physical GPUs behind this adapter (LDA chains have more than one).
    pub physical: u32,
    /// Fan RPM the driver can report; 0 when it reports none.
    pub max_fan_rpm: u32,
    /// °C where throttling begins / damage, from the caps; 0 when not reported.
    pub warning_c: f64,
    pub max_c: f64,
}

#[derive(Clone, Debug)]
pub struct GpuReading {
    pub adapter: GpuAdapter,
    /// °C, None when the driver reports no temperature.
    pub temperature: Option<f64>,
    /// Fan RPM, None when the adapter reports no fan.
    pub fan_rpm: Option<u32>,
}

/// D3DKMT_QUERYADAPTERINFO: hAdapter, Type, pPrivateDriverData, PrivateDriverDataSize.
#[repr(C)]
struct QueryInfo {
    adapter: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}

fn query(handle: u32, kind: u32, data: &mut [u8]) -> bool {
    let Some(api) = api() else { return false };
    let mut q = QueryInfo {
        adapter: handle,
        kind,
        data: data.as_mut_ptr() as *mut c_void,
        size: data.len() as u32,
    };
    unsafe { (api.query_adapter_info)(&mut q as *mut QueryInfo as *mut c_void) >= 0 }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

fn close_adapter(handle: u32) {
    if let Some(api) = api() {
        let mut h = handle;
        unsafe { (api.close_adapter)(&mut h as *mut u32 as *mut c_void) };
    }
}

/// D3DKMT_ENUMADAPTERS2: NumAdapters, pAdapters.
#[repr(C)]
struct EnumAdapters2 {
    count: u32,
    adapters: *mut u8,
}

/// The physical GPUs (render-capable, not the Basic Render Driver, not indirect display). The
/// handles stay open until close_gpu_adapters().
pub fn open_gpu_adapters() -> Vec<GpuAdapter> {
    let Some(api) = api() else { return Vec::new() };
    let mut head = EnumAdapters2 {
        count: 0,
        adapters: std::ptr::null_mut(),
    };
    if unsafe { (api.enum_adapters2)(&mut head as *mut EnumAdapters2 as *mut c_void) } < 0 || head.count == 0 {
        return Vec::new();
    }
    let mut list = vec![0u8; head.count as usize * ADAPTERINFO_SIZE];
    head.adapters = list.as_mut_ptr();
    if unsafe { (api.enum_adapters2)(&mut head as *mut EnumAdapters2 as *mut c_void) } < 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..head.count as usize {
        let handle = u32_at(&list, i * ADAPTERINFO_SIZE);
        let mut kind = [0u8; 4];
        let flags = if query(handle, KMTQAITYPE_ADAPTERTYPE, &mut kind) {
            u32::from_le_bytes(kind)
        } else {
            0
        };
        if flags & TYPE_RENDER == 0 || flags & (TYPE_SOFTWARE | TYPE_INDIRECT_DISPLAY) != 0 {
            close_adapter(handle);
            continue;
        }
        let mut registry = vec![0u8; 4 * 520];
        let mut name = "GPU".to_string();
        if query(handle, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut registry) {
            let units: Vec<u16> = registry[..1040]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..end]).trim().to_string();
            if !text.is_empty() {
                name = text;
            }
        }
        let mut physical = [0u8; 4];
        let n = if query(handle, KMTQAITYPE_PHYSICALADAPTERCOUNT, &mut physical) {
            u32::from_le_bytes(physical)
        } else {
            1
        };
        let mut caps = [0u8; 40];
        let has_caps = query(handle, KMTQAITYPE_ADAPTERPERFDATA_CAPS, &mut caps);
        out.push(GpuAdapter {
            handle,
            name,
            physical: n.max(1),
            max_fan_rpm: if has_caps { u32_at(&caps, 24) } else { 0 },
            max_c: if has_caps { u32_at(&caps, 28) as f64 / 10.0 } else { 0.0 },
            warning_c: if has_caps { u32_at(&caps, 32) as f64 / 10.0 } else { 0.0 },
        });
    }
    out
}

pub fn close_gpu_adapters(adapters: &[GpuAdapter]) {
    for a in adapters {
        close_adapter(a.handle);
    }
}

/// One ADAPTERPERFDATA per physical GPU; None when an adapter went away (open the list again).
pub fn read_gpus(adapters: &[GpuAdapter]) -> Option<Vec<GpuReading>> {
    let mut out = Vec::new();
    for adapter in adapters {
        for index in 0..adapter.physical {
            let mut perf = [0u8; 64];
            perf[..4].copy_from_slice(&index.to_le_bytes());
            if !query(adapter.handle, KMTQAITYPE_ADAPTERPERFDATA, &mut perf) {
                return None;
            }
            let fan = u32_at(&perf, 48);
            let temperature = u32_at(&perf, 56);
            out.push(GpuReading {
                adapter: adapter.clone(),
                temperature: (temperature > 0).then(|| temperature as f64 / 10.0),
                fan_rpm: (adapter.max_fan_rpm > 0 || fan > 0).then_some(fan),
            });
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- ACPI thermal zones (PDH)

const PDH_FMT_DOUBLE: u32 = 0x200;
const PDH_MORE_DATA: u32 = 0x8000_07d2;
/// PDH_FMT_COUNTERVALUE_ITEM_W: szName, { CStatus, double }.
const ITEM_SIZE: usize = 24;

pub struct ThermalZones {
    query: isize,
    counter: isize,
    /// "High Precision Temperature" is in tenths of a kelvin; "Temperature" in whole kelvin.
    scale: f64,
}

/// Opens a PDH query on every "Thermal Zone Information" instance; None when the set is missing.
pub fn open_thermal_zones() -> Option<ThermalZones> {
    let api = api()?;
    let (open, add, collect, close) = (api.pdh_open?, api.pdh_add?, api.pdh_collect?, api.pdh_close?);
    let mut query = 0isize;
    if unsafe { open(std::ptr::null(), 0, &mut query) } != 0 {
        return None;
    }
    for (name, scale) in [("High Precision Temperature", 10.0), ("Temperature", 1.0)] {
        let path = HSTRING::from(format!("\\Thermal Zone Information(*)\\{name}"));
        let mut counter = 0isize;
        if unsafe { add(query, PCWSTR(path.as_ptr()).0, 0, &mut counter) } != 0 {
            continue;
        }
        if unsafe { collect(query) } != 0 {
            break;
        }
        let zones = ThermalZones { query, counter, scale };
        if !read_thermal_zones(&zones, false).is_empty() {
            return Some(zones);
        }
        break;
    }
    unsafe { close(query) };
    None
}

/// Each zone's temperature in °C, by instance name ("\_TZ.TZ00"); empty when the read fails.
pub fn read_thermal_zones(zones: &ThermalZones, collect: bool) -> Vec<(String, f64)> {
    let Some(api) = api() else { return Vec::new() };
    let (Some(collect_fn), Some(array)) = (api.pdh_collect, api.pdh_array) else {
        return Vec::new();
    };
    if collect && unsafe { collect_fn(zones.query) } != 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; 1024];
    let (mut size, mut count) = (buf.len() as u32, 0u32);
    let mut status = unsafe { array(zones.counter, PDH_FMT_DOUBLE, &mut size, &mut count, buf.as_mut_ptr()) };
    if status == PDH_MORE_DATA {
        buf = vec![0u8; size as usize + 256];
        size = buf.len() as u32;
        status = unsafe { array(zones.counter, PDH_FMT_DOUBLE, &mut size, &mut count, buf.as_mut_ptr()) };
    }
    if status != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..count as usize {
        let at = i * ITEM_SIZE;
        if at + ITEM_SIZE > buf.len() {
            break;
        }
        // CStatus: PDH_CSTATUS_VALID_DATA / NEW_DATA.
        if u32_at(&buf, at + 8) > 1 {
            continue;
        }
        let kelvin = f64::from_le_bytes(buf[at + 16..at + 24].try_into().unwrap_or_default()) / zones.scale;
        // 0 K: the zone reports nothing.
        if kelvin <= 200.0 {
            continue;
        }
        let name_ptr = usize::from_le_bytes(buf[at..at + 8].try_into().unwrap_or_default()) as *const u16;
        let name = if name_ptr.is_null() {
            String::new()
        } else {
            unsafe {
                let mut len = 0;
                while len < 256 && *name_ptr.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, len))
            }
        };
        out.push((name, ((kelvin - 273.15) * 10.0).round() / 10.0));
    }
    out
}

pub fn close_thermal_zones(zones: &ThermalZones) {
    if let Some(close) = api().and_then(|a| a.pdh_close) {
        unsafe { close(zones.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real sensors (needs a Windows session).
    #[test]
    #[ignore]
    fn reads_the_sensors() {
        let adapters = open_gpu_adapters();
        for r in read_gpus(&adapters).unwrap_or_default() {
            eprintln!(
                "{} temp {:?} fan {:?} max {}",
                r.adapter.name, r.temperature, r.fan_rpm, r.adapter.max_c
            );
        }
        close_gpu_adapters(&adapters);
        if let Some(z) = open_thermal_zones() {
            eprintln!("zones {:?}", read_thermal_zones(&z, true));
            close_thermal_zones(&z);
        } else {
            eprintln!("no thermal zones");
        }
    }
}
