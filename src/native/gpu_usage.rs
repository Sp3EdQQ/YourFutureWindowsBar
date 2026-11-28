//! GPU load as Task Manager shows it: the busiest engine of the busiest GPU. Modelled on opentaskbar's
//! `SystemSensors.SampleGpuUsage` (MIT):
//!  - first choice: the running time of every GPU node (engine) from the graphics kernel,
//!    D3DKMTQueryStatistics(D3DKMT_QUERYSTATISTICS_NODE), sampled twice; cheap (a few µs per node);
//!  - fallback: the PDH "GPU Engine(*)\Utilization Percentage" counters (Task Manager's own source),
//!    summed per GPU and engine type over every process. That table is large (one instance per
//!    process and engine), which is why it is only the fallback, as in opentaskbar.
//!
//! Both are blocking enough to stay off the UI thread: the service samples on a worker.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{HSTRING, PCSTR, PCWSTR};

type Fn1 = unsafe extern "system" fn(*mut c_void) -> i32;
type Raw = unsafe extern "system" fn() -> isize;
type PdhOpen = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
type PdhAdd = unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
type PdhCollect = unsafe extern "system" fn(isize) -> u32;
type PdhArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;
type PdhClose = unsafe extern "system" fn(isize) -> u32;

struct Kmt {
    enum_adapters2: Fn1,
    query_statistics: Fn1,
    query_adapter_info: Fn1,
    close_adapter: Fn1,
}

struct Pdh {
    open: PdhOpen,
    add: PdhAdd,
    collect: PdhCollect,
    array: PdhArray,
    close: PdhClose,
}

fn proc_addr(lib: &str, name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let module = LoadLibraryW(&HSTRING::from(lib)).ok()?;
        let c = std::ffi::CString::new(name).ok()?;
        GetProcAddress(module, PCSTR(c.as_ptr() as *const u8))
    }
}

fn kmt() -> Option<&'static Kmt> {
    static API: OnceLock<Option<Kmt>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let g = |n| proc_addr("gdi32.dll", n).map(|f| std::mem::transmute::<_, Fn1>(f));
        Some(Kmt {
            enum_adapters2: g("D3DKMTEnumAdapters2")?,
            query_statistics: g("D3DKMTQueryStatistics")?,
            query_adapter_info: g("D3DKMTQueryAdapterInfo")?,
            close_adapter: g("D3DKMTCloseAdapter")?,
        })
    })
    .as_ref()
}

fn pdh() -> Option<&'static Pdh> {
    static API: OnceLock<Option<Pdh>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let p = |n| proc_addr("pdh.dll", n);
        Some(Pdh {
            open: std::mem::transmute::<Raw, PdhOpen>(p("PdhOpenQueryW")?),
            add: std::mem::transmute::<Raw, PdhAdd>(p("PdhAddEnglishCounterW")?),
            collect: std::mem::transmute::<Raw, PdhCollect>(p("PdhCollectQueryData")?),
            array: std::mem::transmute::<Raw, PdhArray>(p("PdhGetFormattedCounterArrayW")?),
            close: std::mem::transmute::<Raw, PdhClose>(p("PdhCloseQuery")?),
        })
    })
    .as_ref()
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

fn i64_at(b: &[u8], o: usize) -> i64 {
    i64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default())
}

/// One GPU's load in a sample.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuLoad {
    /// "NVIDIA GeForce RTX 4070"; "GPU" when the driver gives no name.
    pub name: String,
    /// Busiest engine, 0..=1.
    pub load: f64,
}

/// Where the numbers come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuSource {
    Kernel,
    Pdh,
}

// ---------------------------------------------------------------- D3DKMT

// d3dkmthk.h: D3DKMT_QUERYSTATISTICS on x64 (Type, AdapterLuid, hProcess, QueryResult at 24, the
// query union at 800). opentaskbar passes a 1048-byte buffer; the same is used here.
const QUERY_ADAPTER: u32 = 0;
const QUERY_NODE: u32 = 5;
const QUERY_SIZE: usize = 1048;
const NODE_ID_AT: usize = 800;
const NODE_RUNNING_TIME_AT: usize = 24;
const ADAPTER_NODE_COUNT_AT: usize = 28;
/// D3DKMT_ADAPTERINFO: hAdapter, AdapterLuid, NumOfSources, bPrecisePresentRegionsPreferred.
const ADAPTERINFO_SIZE: usize = 20;
const KMTQAITYPE_ADAPTERREGISTRYINFO: u32 = 8;
const KMTQAITYPE_ADAPTERTYPE: u32 = 15;
const TYPE_SOFTWARE: u32 = 4;

struct KmtAdapter {
    luid: (u32, u32),
    name: String,
    nodes: u32,
}

/// D3DKMT_QUERYADAPTERINFO: hAdapter, Type, pPrivateDriverData, PrivateDriverDataSize.
#[repr(C)]
struct QueryInfo {
    adapter: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}

fn adapter_info(api: &Kmt, handle: u32, kind: u32, data: &mut [u8]) -> bool {
    let mut q = QueryInfo {
        adapter: handle,
        kind,
        data: data.as_mut_ptr() as *mut c_void,
        size: data.len() as u32,
    };
    unsafe { (api.query_adapter_info)(&mut q as *mut QueryInfo as *mut c_void) >= 0 }
}

fn adapter_name(api: &Kmt, handle: u32) -> String {
    let mut registry = vec![0u8; 4 * 520];
    if !adapter_info(api, handle, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut registry) {
        return "GPU".into();
    }
    let units: Vec<u16> = registry[..1040]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]).trim().to_string();
    if text.is_empty() { "GPU".into() } else { text }
}

fn write_header(buf: &mut [u8], kind: u32, luid: (u32, u32)) {
    buf.fill(0);
    buf[0..4].copy_from_slice(&kind.to_le_bytes());
    buf[4..8].copy_from_slice(&luid.0.to_le_bytes());
    buf[8..12].copy_from_slice(&luid.1.to_le_bytes());
}

fn query_statistics(api: &Kmt, buf: &mut [u8]) -> bool {
    unsafe { (api.query_statistics)(buf.as_mut_ptr() as *mut c_void) == 0 }
}

/// D3DKMT_ENUMADAPTERS2: NumAdapters, pAdapters.
#[repr(C)]
struct EnumAdapters2 {
    count: u32,
    adapters: *mut u8,
}

/// The adapters with engines (the Basic Render Driver left out), each closed again at once: only
/// their LUIDs are needed for the statistics.
fn kmt_adapters(api: &Kmt) -> Vec<KmtAdapter> {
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
    let mut buf = vec![0u8; QUERY_SIZE];
    for i in 0..head.count as usize {
        let at = i * ADAPTERINFO_SIZE;
        let handle = u32_at(&list, at);
        let luid = (u32_at(&list, at + 4), u32_at(&list, at + 8));
        let mut kind = [0u8; 4];
        let software = adapter_info(api, handle, KMTQAITYPE_ADAPTERTYPE, &mut kind)
            && u32::from_le_bytes(kind) & TYPE_SOFTWARE != 0;
        if !software {
            write_header(&mut buf, QUERY_ADAPTER, luid);
            if query_statistics(api, &mut buf) {
                let nodes = u32_at(&buf, ADAPTER_NODE_COUNT_AT);
                if (1..128).contains(&nodes) {
                    out.push(KmtAdapter {
                        luid,
                        name: adapter_name(api, handle),
                        nodes,
                    });
                }
            }
        }
        let mut close = handle;
        unsafe { (api.close_adapter)(&mut close as *mut u32 as *mut c_void) };
    }
    out
}

struct KmtSampler {
    adapters: Vec<KmtAdapter>,
    /// Running time (100 ns) of every node at the last sample, adapter by adapter.
    last: Vec<Option<i64>>,
    at: Option<Instant>,
    buf: Vec<u8>,
}

impl KmtSampler {
    fn open() -> Option<KmtSampler> {
        let api = kmt()?;
        let adapters = kmt_adapters(api);
        let nodes: usize = adapters.iter().map(|a| a.nodes as usize).sum();
        (nodes > 0).then(|| KmtSampler {
            adapters,
            last: vec![None; nodes],
            at: None,
            buf: vec![0u8; QUERY_SIZE],
        })
    }

    /// Each GPU's busiest node since the last call; None on the first call or when no node answers.
    fn sample(&mut self) -> Option<Vec<GpuLoad>> {
        let api = kmt()?;
        let now = Instant::now();
        let elapsed_100ns = self.at.map(|at| now.duration_since(at).as_nanos() as f64 / 100.0);
        self.at = Some(now);
        let mut out = Vec::new();
        let mut any = false;
        let mut index = 0;
        for adapter in &self.adapters {
            let mut busiest: Option<f64> = None;
            for node in 0..adapter.nodes {
                let slot = index;
                index += 1;
                write_header(&mut self.buf, QUERY_NODE, adapter.luid);
                self.buf[NODE_ID_AT..NODE_ID_AT + 4].copy_from_slice(&node.to_le_bytes());
                if !query_statistics(api, &mut self.buf) {
                    self.last[slot] = None;
                    continue;
                }
                any = true;
                let running = i64_at(&self.buf, NODE_RUNNING_TIME_AT);
                if let (Some(prev), Some(elapsed)) = (self.last[slot], elapsed_100ns)
                    && running >= prev
                    && elapsed > 0.0
                {
                    let load = ((running - prev) as f64 / elapsed).clamp(0.0, 1.0);
                    busiest = Some(busiest.map_or(load, |b: f64| b.max(load)));
                }
                self.last[slot] = Some(running);
            }
            if let Some(load) = busiest {
                out.push(GpuLoad {
                    name: adapter.name.clone(),
                    load,
                });
            }
        }
        (any && !out.is_empty()).then_some(out)
    }
}

// ---------------------------------------------------------------- PDH

const PDH_FMT_DOUBLE: u32 = 0x200;
const PDH_MORE_DATA: u32 = 0x8000_07d2;
/// PDH_FMT_COUNTERVALUE_ITEM_W: szName, { CStatus, double }.
const ITEM_SIZE: usize = 24;

struct PdhSampler {
    query: isize,
    counter: isize,
    buf: Vec<u8>,
}

impl Drop for PdhSampler {
    fn drop(&mut self) {
        if let Some(api) = pdh() {
            unsafe { (api.close)(self.query) };
        }
    }
}

/// `pid_1234_luid_0x00000000_0x0000F3A1_phys_0_eng_0_engtype_3D` -> ("0x00000000_0x0000F3A1", "3D").
pub fn parse_engine_instance(name: &str) -> Option<(&str, &str)> {
    let luid_at = name.find("_luid_")? + 6;
    let rest = &name[luid_at..];
    let phys = rest.find("_phys_")?;
    let luid = &rest[..phys];
    let after = &rest[phys + 6..];
    let eng = after.find("_eng_")?;
    if after[..eng].is_empty() || !after[..eng].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = &after[eng + 5..];
    let kind = after.find("_engtype_")?;
    if after[..kind].is_empty() || !after[..kind].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((luid, &after[kind + 9..]))
}

/// Each GPU's busiest engine type (0..=1), from (instance, percent) pairs: the processes' shares
/// of one engine add up, as Task Manager adds them.
pub fn busiest_per_gpu(samples: &[(String, f64)]) -> Vec<(String, f64)> {
    let mut engines: HashMap<(&str, &str), f64> = HashMap::new();
    for (name, value) in samples {
        if let Some(key) = parse_engine_instance(name) {
            *engines.entry(key).or_default() += value;
        }
    }
    let mut gpus: Vec<(String, f64)> = Vec::new();
    for ((luid, _), load) in engines {
        match gpus.iter_mut().find(|(l, _)| l == luid) {
            Some((_, max)) => *max = max.max(load),
            None => gpus.push((luid.to_string(), load)),
        }
    }
    gpus.sort_by(|a, b| a.0.cmp(&b.0));
    gpus.into_iter()
        .map(|(l, v)| (l, (v / 100.0).clamp(0.0, 1.0)))
        .collect()
}

impl PdhSampler {
    fn open() -> Option<PdhSampler> {
        let api = pdh()?;
        let mut query = 0isize;
        if unsafe { (api.open)(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let path = HSTRING::from("\\GPU Engine(*)\\Utilization Percentage");
        let mut counter = 0isize;
        if unsafe { (api.add)(query, PCWSTR(path.as_ptr()).0, 0, &mut counter) } != 0 {
            unsafe { (api.close)(query) };
            return None;
        }
        Some(PdhSampler {
            query,
            counter,
            buf: Vec::new(),
        })
    }

    /// The counters since the last collection; None on the first (a rate needs two).
    fn read(&mut self) -> Option<Vec<(String, f64)>> {
        let api = pdh()?;
        if unsafe { (api.collect)(self.query) } != 0 {
            return None;
        }
        let (mut size, mut count) = (self.buf.len() as u32, 0u32);
        let mut status = unsafe {
            (api.array)(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                self.buf.as_mut_ptr(),
            )
        };
        if status == PDH_MORE_DATA && size > 0 {
            self.buf = vec![0u8; size as usize];
            status = unsafe {
                (api.array)(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    self.buf.as_mut_ptr(),
                )
            };
        }
        if status != 0 || count == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let at = i * ITEM_SIZE;
            if at + ITEM_SIZE > self.buf.len() {
                break;
            }
            // CStatus: PDH_CSTATUS_VALID_DATA / NEW_DATA.
            if u32_at(&self.buf, at + 8) > 1 {
                continue;
            }
            let value = f64::from_le_bytes(self.buf[at + 16..at + 24].try_into().unwrap_or_default());
            let ptr = usize::from_le_bytes(self.buf[at..at + 8].try_into().unwrap_or_default()) as *const u16;
            if ptr.is_null() {
                continue;
            }
            // The names point inside the buffer PDH filled.
            let name = unsafe {
                let mut len = 0;
                while len < 512 && *ptr.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
            };
            out.push((name, value));
        }
        (!out.is_empty()).then_some(out)
    }

    fn sample(&mut self) -> Option<Vec<GpuLoad>> {
        let gpus = busiest_per_gpu(&self.read()?);
        (!gpus.is_empty()).then(|| {
            gpus.into_iter()
                .map(|(_, load)| GpuLoad {
                    name: "GPU".into(),
                    load,
                })
                .collect()
        })
    }
}

// ---------------------------------------------------------------- sampler

enum Source {
    Kernel(KmtSampler),
    Pdh(PdhSampler),
}

/// The open source of GPU load. Keep it on one thread at a time (the service holds it in a mutex).
pub struct GpuSampler(Source);

// SAFETY: the PDH handles are plain kernel-side handles, used by one thread at a time.
unsafe impl Send for GpuSampler {}

impl GpuSampler {
    /// The kernel statistics, else the PDH counters; None when neither exists (no GPU, an old
    /// driver, a server without the counter set).
    pub fn open() -> Option<GpuSampler> {
        KmtSampler::open()
            .map(Source::Kernel)
            .or_else(|| PdhSampler::open().map(Source::Pdh))
            .map(GpuSampler)
    }

    pub fn source(&self) -> GpuSource {
        match self.0 {
            Source::Kernel(_) => GpuSource::Kernel,
            Source::Pdh(_) => GpuSource::Pdh,
        }
    }

    /// Each GPU's load since the last call (busiest first); None on the first call.
    pub fn sample(&mut self) -> Option<Vec<GpuLoad>> {
        let mut gpus = match &mut self.0 {
            Source::Kernel(k) => k.sample(),
            Source::Pdh(p) => p.sample(),
        }?;
        gpus.sort_by(|a, b| b.load.total_cmp(&a.load));
        Some(gpus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_instances() {
        assert_eq!(
            parse_engine_instance("pid_1234_luid_0x00000000_0x0000F3A1_phys_0_eng_0_engtype_3D"),
            Some(("0x00000000_0x0000F3A1", "3D"))
        );
        assert_eq!(
            parse_engine_instance("pid_8_luid_0x0_0x1_phys_0_eng_12_engtype_VideoDecode"),
            Some(("0x0_0x1", "VideoDecode"))
        );
        assert_eq!(parse_engine_instance("_Total"), None);
        let samples = vec![
            ("pid_1_luid_0x0_0xA_phys_0_eng_0_engtype_3D".to_string(), 20.0),
            ("pid_2_luid_0x0_0xA_phys_0_eng_0_engtype_3D".to_string(), 25.0),
            ("pid_2_luid_0x0_0xA_phys_0_eng_4_engtype_Copy".to_string(), 60.0),
            ("pid_3_luid_0x0_0xB_phys_0_eng_0_engtype_3D".to_string(), 5.0),
        ];
        assert_eq!(
            busiest_per_gpu(&samples),
            vec![("0x0_0xA".to_string(), 0.6), ("0x0_0xB".to_string(), 0.05)]
        );
    }

    /// Both sources side by side on this machine (needs a Windows session with a GPU).
    #[test]
    #[ignore]
    fn reads_the_gpus() {
        let mut kernel = KmtSampler::open();
        let mut counters = PdhSampler::open();
        for _ in 0..4 {
            let k = kernel.as_mut().and_then(|k| k.sample());
            let p = counters.as_mut().and_then(|p| p.sample());
            eprintln!("kernel {k:?}\npdh    {p:?}");
            std::thread::sleep(std::time::Duration::from_millis(1000));
        }
    }
}
