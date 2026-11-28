//! Port of `src/services/hardware-perf.ts`: network throughput, free space on the system drive and
//! the top processes by CPU and memory, sampled for the hardware widgets.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;

use crate::native::hardware_perf::{disk_space, network_octets, process_snapshot, system_drive_root};
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::native::win32::exe_path_of;
use crate::rt::{self, TimerId};
use crate::services::clock::now_ms;
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::Unsub;

const HISTORY: usize = 30;

// ---------------------------------------------------------------- network

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Network {
    /// Bytes per second.
    pub down: f64,
    pub up: f64,
    pub down_history: Vec<f64>,
    pub up_history: Vec<f64>,
    pub ready: bool,
}

thread_local! {
    pub static NETWORK: Store<Network> = Store::default();
    static LAST_NET: RefCell<Option<(u64, u64, f64)>> = const { RefCell::new(None) };
    static NET_POLLER: OnceCell<Poller> = const { OnceCell::new() };
    pub static STORAGE: Store<Storage> = Store::new(Storage { root: "C:\\".into(), ..Default::default() });
    pub static PROCESSES: Store<Processes> = Store::default();
    static LAST_TIMES: RefCell<HashMap<(u64, i64), i64>> = RefCell::new(HashMap::new());
    static PROC_POLLER: OnceCell<Poller> = const { OnceCell::new() };
}

pub fn network() -> Network {
    NETWORK.with(|n| n.get().clone())
}

fn push(history: &[f64], v: f64) -> Vec<f64> {
    let mut h = history.to_vec();
    h.push(v);
    let skip = h.len().saturating_sub(HISTORY);
    h.split_off(skip)
}

fn sample_network() {
    let now = now_ms();
    let Some((received, sent)) = network_octets() else {
        return;
    };
    let prev = LAST_NET.with(|l| l.replace(Some((received, sent, now))));
    let Some((pr, ps, at)) = prev else { return };
    let seconds = ((now - at) / 1000.0).max(0.25);
    // An adapter going down or up changes the sum: never show a negative rate.
    let down = (received as f64 - pr as f64).max(0.0) / seconds;
    let up = (sent as f64 - ps as f64).max(0.0) / seconds;
    NETWORK.with(|n| {
        n.update(|n| {
            n.down = down;
            n.up = up;
            n.down_history = push(&n.down_history, down);
            n.up_history = push(&n.up_history, up);
            n.ready = true;
        })
    });
}

pub fn network_poller() -> Unsub {
    NET_POLLER.with(|p| {
        p.get_or_init(|| Poller::new(1000, false, |_| sample_network()))
            .acquire()
    })
}

// ---------------------------------------------------------------- storage

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Storage {
    pub root: String,
    pub free: u64,
    pub total: u64,
    pub ready: bool,
}

pub fn storage() -> Storage {
    STORAGE.with(|s| s.get().clone())
}

fn read_storage() {
    let root = system_drive_root();
    let space = disk_space(&root);
    STORAGE.with(|s| {
        s.update_if_changed(|s| {
            s.root = root;
            if let Some((free, total)) = space {
                s.free = free;
                s.total = total;
                s.ready = true;
            }
        })
    });
}

/// Free space is read when the shell reports it changed (SHCNE_FREESPACE: emptying the Recycle
/// Bin, shell copies and deletes, a drive coming or going), as Explorer's This PC follows it.
pub fn storage_poller() -> Unsub {
    read_storage();
    let timer: std::rc::Rc<std::cell::Cell<Option<TimerId>>> = Default::default();
    let t = timer.clone();
    let off = on_shell_event(move |e| {
        if !matches!(e, ShellEvent::FreeSpace) {
            return;
        }
        rt::clear_slot(&t);
        t.set(Some(rt::set_timeout(300, read_storage)));
    });
    Box::new(move || {
        rt::clear_slot(&timer);
        off();
    })
}

// ---------------------------------------------------------------- processes

#[derive(Clone, Debug, PartialEq)]
pub struct TopProcess {
    /// Image name without ".exe".
    pub name: String,
    /// Full exe path of one of its processes (for the icon), "" when access is denied.
    pub path: String,
    /// Number of processes grouped under it.
    pub count: usize,
    /// CPU share 0..100 (top_cpu) or private working set in bytes (top_ram).
    pub value: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Processes {
    pub top_cpu: Vec<TopProcess>,
    pub top_ram: Vec<TopProcess>,
    pub ready: bool,
}

pub fn processes() -> Processes {
    PROCESSES.with(|p| p.get().clone())
}

struct Group {
    name: String,
    pid: u64,
    count: usize,
    value: f64,
}

fn display_name(image: &str) -> String {
    let lower = image.to_lowercase();
    if lower.ends_with(".exe") {
        image[..image.len() - 4].to_string()
    } else {
        image.to_string()
    }
}

fn top(groups: HashMap<String, Group>, n: usize) -> Vec<TopProcess> {
    let mut list: Vec<Group> = groups.into_values().collect();
    list.sort_by(|a, b| b.value.total_cmp(&a.value));
    list.into_iter()
        .take(n)
        .map(|g| TopProcess {
            name: display_name(&g.name),
            path: exe_path_of(g.pid as u32),
            count: g.count,
            value: g.value,
        })
        .collect()
}

/// Writes a top list only when what it shows changed (values compared at `unit`: 1 MB, 1 %).
fn shape(list: &[TopProcess], unit: f64) -> Vec<(String, usize, i64)> {
    list.iter()
        .map(|p| (p.name.clone(), p.count, (p.value / unit).round() as i64))
        .collect()
}

fn sample_processes() {
    let list = process_snapshot();
    if list.is_empty() {
        return;
    }
    let mut times = HashMap::new();
    let mut total: i64 = 0;
    let mut ram: HashMap<String, Group> = HashMap::new();
    let mut deltas = Vec::new();
    let last = LAST_TIMES.with(|l| std::mem::take(&mut *l.borrow_mut()));
    for p in &list {
        let key = (p.pid, p.created);
        times.insert(key, p.cpu_time);
        let delta = match last.get(&key) {
            Some(&prev) if p.cpu_time > prev => p.cpu_time - prev,
            _ => 0,
        };
        // The idle process (pid 0) takes the unused share: all deltas together are the elapsed CPU time.
        total += delta;
        // "Memory Compression" is the kernel's store of compressed pages, not an app: Task
        // Manager's Processes list leaves it out, so do we.
        if p.pid == 0 || p.name.is_empty() || p.name == "Memory Compression" {
            continue;
        }
        deltas.push((p.pid, p.name.clone(), delta));
        let g = ram.entry(p.name.to_lowercase()).or_insert(Group {
            name: p.name.clone(),
            pid: p.pid,
            count: 0,
            value: 0.0,
        });
        g.count += 1;
        g.value += p.private_bytes as f64;
    }
    let primed = !last.is_empty();
    LAST_TIMES.with(|l| *l.borrow_mut() = times);
    let top_ram = top(ram, 3);
    PROCESSES.with(|s| {
        if shape(&s.get().top_ram, 1048576.0) != shape(&top_ram, 1048576.0) {
            s.update(|s| s.top_ram = top_ram);
        }
    });
    if !primed || total <= 0 {
        return;
    }
    let mut cpu: HashMap<String, Group> = HashMap::new();
    for (pid, name, delta) in deltas {
        let g = cpu.entry(name.to_lowercase()).or_insert(Group {
            name: name.clone(),
            pid,
            count: 0,
            value: 0.0,
        });
        g.count += 1;
        g.value += ((delta as i128 * 10000 / total as i128) as f64) / 100.0;
    }
    let top_cpu = top(cpu, 3);
    PROCESSES.with(|s| {
        if shape(&s.get().top_cpu, 1.0) != shape(&top_cpu, 1.0) {
            s.update(|s| s.top_cpu = top_cpu);
        }
        if !s.get().ready {
            s.update(|s| s.ready = true);
        }
    });
}

pub fn process_poller() -> Unsub {
    PROC_POLLER.with(|p| {
        p.get_or_init(|| Poller::new(2000, false, |_| sample_processes()))
            .acquire()
    })
}

// ---------------------------------------------------------------- formatting

/// A number as Polish writes it: a decimal comma, thousands grouped by a non-breaking space from
/// five digits on ("1234,5", "12 345"), as Intl.NumberFormat("pl-PL") does.
pub fn pl_number(value: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, value.abs());
    let (int, frac) = s.split_once('.').map_or((s.as_str(), ""), |(a, b)| (a, b));
    let mut grouped = String::new();
    let group = int.len() >= 5;
    for (i, c) in int.chars().enumerate() {
        if group && i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push('\u{a0}');
        }
        grouped.push(c);
    }
    let sign = if value < 0.0 && s.chars().any(|c| c.is_ascii_digit() && c != '0') {
        "-"
    } else {
        ""
    };
    if frac.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped},{frac}")
    }
}

/// "12,3 MB" style sizes, binary units like Explorer.
pub fn format_bytes(bytes: f64, digits: usize) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut value, mut unit) = (bytes, 0);
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let d = if unit == 0 || value >= 100.0 { 0 } else { digits };
    format!("{} {}", pl_number(value, d), units[unit])
}

/// Network rate in bits per second like Task Manager ("2,4 Mbps").
pub fn format_rate(bytes_per_second: f64) -> String {
    let units = ["bps", "Kbps", "Mbps", "Gbps"];
    let (mut value, mut unit) = (bytes_per_second * 8.0, 0);
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let d = if unit == 0 || value >= 100.0 { 0 } else { 1 };
    format!("{} {}", pl_number(value, d), units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_polish() {
        assert_eq!(pl_number(1234.5, 1), "1234,5");
        assert_eq!(pl_number(12345.0, 0), "12\u{a0}345");
        assert_eq!(pl_number(12.0, 0), "12");
        assert_eq!(format_bytes(1536.0, 1), "1,5 KB");
        assert_eq!(format_bytes(148.0 * 1024f64.powi(3), 0), "148 GB");
        assert_eq!(format_rate(300_000.0), "2,4 Mbps");
        assert_eq!(format_rate(10.0), "80 bps");
    }
}
