//! Port of `src/native/hardware-perf.ts`: hardware counters from the sources Task Manager uses: the
//! IP Helper interface table for network throughput, GetDiskFreeSpaceExW for drives and the process
//! list of NtQuerySystemInformation(SystemProcessInformation) for per-process CPU time and private
//! working set.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfEntry2, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::core::{HSTRING, PCSTR, w};

use crate::services::clock::now_ms;

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_OPER_STATUS_UP: i32 = 1;
const FLAG_HARDWARE: u8 = 1;
const FLAG_FILTER: u8 = 2;
/// The whole table is read again this often, so adapters plugged in later are counted too.
const RESCAN_MS: f64 = 30_000.0;

thread_local! {
    static INTERFACES: RefCell<Option<(Vec<u32>, f64)>> = const { RefCell::new(None) };
    static PROC_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static NAMES: RefCell<HashMap<(u64, i64), String>> = RefCell::new(HashMap::new());
}

/// The physical interfaces (hardware, not a filter layer, not loopback), up or not.
fn scan_interfaces() -> Option<Vec<u32>> {
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).is_err() || table.is_null() {
            return None;
        }
        let count = (*table).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), count);
        let indexes = rows
            .iter()
            .filter(|r| {
                let flags = r.InterfaceAndOperStatusFlags._bitfield;
                flags & FLAG_HARDWARE != 0 && flags & FLAG_FILTER == 0 && r.Type != IF_TYPE_SOFTWARE_LOOPBACK
            })
            .map(|r| r.InterfaceIndex)
            .collect();
        FreeMibTable(table as *const c_void);
        Some(indexes)
    }
}

/// Total bytes received/sent by the physical interfaces that are up, as Task Manager's adapter
/// graphs count them. The whole table costs ~1 ms; the few physical interfaces are found there every
/// 30 s and read one by one (GetIfEntry2, a few µs each).
pub fn network_octets() -> Option<(u64, u64)> {
    let now = now_ms();
    let stale = INTERFACES.with(|i| i.borrow().as_ref().is_none_or(|(_, at)| now - at > RESCAN_MS));
    if stale {
        let scanned = scan_interfaces()?;
        INTERFACES.with(|i| *i.borrow_mut() = Some((scanned, now)));
    }
    let indexes = INTERFACES.with(|i| i.borrow().as_ref().map(|(v, _)| v.clone()))?;
    let (mut received, mut sent) = (0u64, 0u64);
    for index in indexes {
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            ..Default::default()
        };
        // An interface that went away: the table is read again on the next sample.
        if unsafe { GetIfEntry2(&mut row) }.is_err() {
            INTERFACES.with(|i| i.borrow_mut().as_mut().map(|(_, at)| *at = 0.0));
            continue;
        }
        if row.OperStatus.0 != IF_OPER_STATUS_UP {
            continue;
        }
        received += row.InOctets;
        sent += row.OutOctets;
    }
    Some((received, sent))
}

/// Root of the drive Windows is installed on ("C:\").
pub fn system_drive_root() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n >= 2 {
        format!("{}\\", String::from_utf16_lossy(&buf[..2]))
    } else {
        "C:\\".into()
    }
}

/// Space on a volume in bytes: `free` is what the user can still write (as Explorer shows it).
pub fn disk_space(root: &str) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(root), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((free, total))
}

#[derive(Clone, Debug)]
pub struct ProcessSample {
    pub pid: u64,
    /// Image name ("chrome.exe"); "" for the idle process.
    pub name: String,
    /// CreateTime, so a reused pid is not mistaken for the old process.
    pub created: i64,
    /// User + kernel time in 100 ns units.
    pub cpu_time: i64,
    /// Private working set in bytes (Task Manager's "Memória").
    pub private_bytes: u64,
}

type NtQuery = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;

fn nt_query() -> Option<NtQuery> {
    static F: std::sync::OnceLock<Option<NtQuery>> = std::sync::OnceLock::new();
    *F.get_or_init(|| unsafe {
        let ntdll = LoadLibraryW(w!("ntdll.dll")).ok()?;
        let f = GetProcAddress(ntdll, PCSTR(c"NtQuerySystemInformation".as_ptr() as *const u8))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQuery>(f))
    })
}

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc000_0004_u32 as i32;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}
fn i64_at(b: &[u8], o: usize) -> i64 {
    i64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default())
}

/// Every process with its CPU time and private working set (SYSTEM_PROCESS_INFORMATION, x64 layout).
pub fn process_snapshot() -> Vec<ProcessSample> {
    let Some(query) = nt_query() else { return Vec::new() };
    PROC_BUF.with(|buf| {
        let mut buf = buf.borrow_mut();
        if buf.is_empty() {
            buf.resize(1 << 20, 0);
        }
        let mut status = -1;
        for _ in 0..4 {
            let mut needed = 0u32;
            status = unsafe {
                query(
                    SYSTEM_PROCESS_INFORMATION,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut needed,
                )
            };
            if status != STATUS_INFO_LENGTH_MISMATCH {
                break;
            }
            let grow = (needed as usize + 128 * 1024).max(buf.len() * 2);
            buf.resize(grow, 0);
        }
        if status < 0 {
            return Vec::new();
        }
        let base = buf.as_ptr() as usize;
        let len = buf.len();
        let mut out = Vec::new();
        let mut seen = HashMap::new();
        let mut offset = 0usize;
        loop {
            if offset + 88 > len {
                break;
            }
            let next = u32_at(&buf, offset) as usize;
            let name_bytes = u16::from_le_bytes([buf[offset + 56], buf[offset + 57]]) as usize;
            let name_ptr = i64_at(&buf, offset + 64) as usize;
            let pid = i64_at(&buf, offset + 80) as u64;
            let created = i64_at(&buf, offset + 32);
            // Names are decoded once per process (pid + creation time), not on every sample.
            let id = (pid, created);
            let name = NAMES.with(|n| n.borrow().get(&id).cloned()).unwrap_or_else(|| {
                if name_bytes == 0 || name_ptr == 0 {
                    return String::new();
                }
                // ImageName.Buffer points inside the buffer passed in.
                let rel = name_ptr.wrapping_sub(base);
                if rel + name_bytes <= len {
                    let units: Vec<u16> = buf[rel..rel + name_bytes]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::new()
                }
            });
            seen.insert(id, name.clone());
            out.push(ProcessSample {
                pid,
                name,
                created,
                cpu_time: i64_at(&buf, offset + 40) + i64_at(&buf, offset + 48),
                private_bytes: i64_at(&buf, offset + 8).max(0) as u64,
            });
            if next == 0 || offset + next >= len {
                break;
            }
            offset += next;
        }
        NAMES.with(|n| *n.borrow_mut() = seen);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_counters() {
        assert!(system_drive_root().ends_with(":\\"));
        let (free, total) = disk_space(&system_drive_root()).unwrap();
        assert!(total > 0 && free <= total);
        let list = process_snapshot();
        assert!(list.iter().any(|p| p.pid == std::process::id() as u64));
        assert!(network_octets().is_some());
    }
}
