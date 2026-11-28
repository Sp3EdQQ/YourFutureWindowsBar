//! GPU load for the GPU ring: sampled every 1.5 s on a worker while a widget shows it and the dock
//! can be seen (as the CPU/RAM sampling). The sampler (kernel statistics or PDH counters) stays open
//! between samples and is closed when the last widget goes away.

use std::cell::{Cell, OnceCell};
use std::sync::Mutex;

use crate::native::gpu_usage::{GpuLoad, GpuSampler, GpuSource};
use crate::rt;
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

const SAMPLE_MS: u64 = 1500;
const HISTORY: usize = 24;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuUsage {
    /// True once a load was read.
    pub ready: bool,
    /// True when this machine has neither source (no GPU counters at all).
    pub missing: bool,
    /// Busiest engine of the busiest GPU, 0–100.
    pub percent: u32,
    /// Each GPU, busiest first: (name, 0–100).
    pub gpus: Vec<(String, u32)>,
    pub history: Vec<f64>,
    pub source: Option<GpuSource>,
}

enum Opened {
    Unopened,
    Missing,
    Open(GpuSampler),
}

static SAMPLER: Mutex<Opened> = Mutex::new(Opened::Unopened);

thread_local! {
    pub static GPU_USAGE: Store<GpuUsage> = Store::default();
    static POLLER: OnceCell<Poller> = const { OnceCell::new() };
    static USERS: Cell<usize> = const { Cell::new(0) };
}

pub fn gpu_usage() -> GpuUsage {
    GPU_USAGE.with(|g| g.get().clone())
}

enum Sample {
    Missing,
    /// The first read of a fresh sampler: rates need two.
    Primed,
    Read(Vec<GpuLoad>, GpuSource),
}

fn read() -> Sample {
    let mut slot = SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*slot, Opened::Unopened) {
        *slot = GpuSampler::open().map_or(Opened::Missing, Opened::Open);
        // A load is a difference of two reads: prime it now so the first tick has a value.
        if let Opened::Open(s) = &mut *slot {
            s.sample();
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    match &mut *slot {
        Opened::Open(s) => match s.sample() {
            Some(gpus) => Sample::Read(gpus, s.source()),
            None => Sample::Primed,
        },
        _ => Sample::Missing,
    }
}

fn percent(load: f64) -> u32 {
    js_round(load * 100.0).clamp(0.0, 100.0) as u32
}

fn tick(guard: crate::services::poller::TickGuard) {
    rt::spawn(read, move |sample| {
        let _guard = guard;
        GPU_USAGE.with(|g| {
            g.update_if_changed(|g| match sample {
                Sample::Missing => g.missing = true,
                Sample::Primed => {}
                Sample::Read(gpus, source) => {
                    g.percent = gpus.first().map_or(0, |b| percent(b.load));
                    g.gpus = gpus.iter().map(|x| (x.name.clone(), percent(x.load))).collect();
                    g.history.push(g.percent as f64);
                    let excess = g.history.len().saturating_sub(HISTORY);
                    g.history.drain(..excess);
                    g.source = Some(source);
                    g.ready = true;
                }
            })
        });
    });
}

/// GPU load while acquired; the sampler is closed when the last user leaves.
pub fn gpu_poller() -> Unsub {
    USERS.with(|u| u.set(u.get() + 1));
    let release = POLLER.with(|p| p.get_or_init(|| Poller::new(SAMPLE_MS, false, tick)).acquire());
    let released = Cell::new(false);
    Box::new(move || {
        if released.replace(true) {
            return;
        }
        release();
        let last = USERS.with(|u| {
            u.set(u.get() - 1);
            u.get() == 0
        });
        if last {
            // Closed on a worker: a sample may still hold the lock there.
            rt::spawn_detached(|| {
                let mut slot = SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(*slot, Opened::Open(_)) {
                    *slot = Opened::Unopened;
                }
            });
            GPU_USAGE.with(|g| {
                g.update_if_changed(|g| {
                    g.ready = false;
                    g.history.clear();
                })
            });
        }
    })
}
