//! Port of `src/services/thermal.ts`: sampled temperatures (Windows sends no change notification
//! for sensors): every 2 s while a widget uses them and the dock can be seen.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};

use crate::native::thermal::{
    GpuAdapter, ThermalZones, close_gpu_adapters, open_gpu_adapters, open_thermal_zones, read_gpus, read_thermal_zones,
};
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::Unsub;

const SAMPLE_MS: u64 = 2000;
const HISTORY: usize = 30;

#[derive(Clone, Debug, PartialEq)]
pub struct GpuTemperature {
    pub name: String,
    pub celsius: f64,
    /// °C where the driver says the GPU throttles / is at its limit; 0 when not reported.
    pub warning_c: f64,
    pub max_c: f64,
    pub fan_rpm: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thermal {
    /// True once the GPUs were read at least once.
    pub gpu_read: bool,
    /// GPUs whose driver reports a temperature, hottest first.
    pub gpus: Vec<GpuTemperature>,
    /// Temperature history of the hottest GPU, oldest first.
    pub gpu_history: Vec<f64>,
    pub zones_read: bool,
    /// Hottest live ACPI thermal zone in °C (a zone that never changes is a static firmware value).
    pub zone: Option<f64>,
}

/// The zones' state: not opened yet, missing on this machine, or open.
enum Zones {
    Unopened,
    Missing,
    Open(ThermalZones),
}

thread_local! {
    pub static THERMAL: Store<Thermal> = Store::default();
    static ADAPTERS: RefCell<Option<Vec<GpuAdapter>>> = const { RefCell::new(None) };
    static GPU_POLLER: OnceCell<Poller> = const { OnceCell::new() };
    static GPU_USERS: Cell<usize> = const { Cell::new(0) };
    static ZONES: RefCell<Zones> = const { RefCell::new(Zones::Unopened) };
    static FIRST: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    static LIVE: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static ZONE_POLLER: OnceCell<Poller> = const { OnceCell::new() };
}

pub fn thermal() -> Thermal {
    THERMAL.with(|t| t.get().clone())
}

fn sample_gpus() {
    let adapters = ADAPTERS.with(|a| a.borrow_mut().get_or_insert_with(open_gpu_adapters).clone());
    let readings = match read_gpus(&adapters) {
        Some(r) => r,
        None => {
            // An adapter went away (driver update, eGPU unplugged): open the list again.
            close_gpu_adapters(&adapters);
            let fresh = open_gpu_adapters();
            let r = read_gpus(&fresh).unwrap_or_default();
            ADAPTERS.with(|a| *a.borrow_mut() = Some(fresh));
            r
        }
    };
    let mut gpus: Vec<GpuTemperature> = readings
        .into_iter()
        .filter_map(|r| {
            Some(GpuTemperature {
                celsius: r.temperature?,
                name: r.adapter.name,
                warning_c: r.adapter.warning_c,
                max_c: r.adapter.max_c,
                fan_rpm: r.fan_rpm,
            })
        })
        .collect();
    gpus.sort_by(|a, b| b.celsius.total_cmp(&a.celsius));
    THERMAL.with(|t| {
        t.update_if_changed(|t| {
            t.gpu_history = match gpus.first() {
                Some(g) => {
                    let mut h = t.gpu_history.clone();
                    h.push(g.celsius);
                    let skip = h.len().saturating_sub(HISTORY);
                    h.split_off(skip)
                }
                None => Vec::new(),
            };
            t.gpus = gpus;
            t.gpu_read = true;
        })
    });
}

/// GPU temperatures while acquired; the adapter handles are closed when the last user leaves.
pub fn gpu_thermal() -> Unsub {
    GPU_USERS.with(|u| u.set(u.get() + 1));
    let release = GPU_POLLER.with(|p| {
        p.get_or_init(|| Poller::new(SAMPLE_MS, false, |_| sample_gpus()))
            .acquire()
    });
    let released = Cell::new(false);
    Box::new(move || {
        if released.replace(true) {
            return;
        }
        release();
        if GPU_USERS.with(|u| {
            u.set(u.get() - 1);
            u.get()
        }) == 0
            && let Some(a) = ADAPTERS.with(|a| a.borrow_mut().take())
        {
            close_gpu_adapters(&a);
        }
    })
}

fn sample_zones() {
    let opened = ZONES.with(|z| {
        let mut z = z.borrow_mut();
        if matches!(*z, Zones::Unopened) {
            *z = open_thermal_zones().map_or(Zones::Missing, Zones::Open);
        }
        matches!(*z, Zones::Open(_))
    });
    THERMAL.with(|t| t.update_if_changed(|t| t.zones_read = true));
    if !opened {
        return;
    }
    let readings = ZONES.with(|z| match &*z.borrow() {
        Zones::Open(zones) => read_thermal_zones(zones, true),
        _ => Vec::new(),
    });
    let mut hottest: Option<f64> = None;
    for (name, celsius) in readings {
        let first = FIRST.with(|f| f.borrow().get(&name).copied());
        match first {
            None => {
                FIRST.with(|f| f.borrow_mut().insert(name.clone(), celsius));
            }
            Some(v) if v != celsius => {
                LIVE.with(|l| l.borrow_mut().insert(name.clone()));
            }
            _ => {}
        }
        if LIVE.with(|l| l.borrow().contains(&name)) && hottest.is_none_or(|h| celsius > h) {
            hottest = Some(celsius);
        }
    }
    THERMAL.with(|t| t.update_if_changed(|t| t.zone = hottest));
}

/// The hottest live ACPI thermal zone while acquired. The PDH query stays open.
pub fn zone_thermal() -> Unsub {
    ZONE_POLLER.with(|p| {
        p.get_or_init(|| Poller::new(SAMPLE_MS, false, |_| sample_zones()))
            .acquire()
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hottest {
    pub celsius: f64,
    /// "GPU" or "Strefa termiczna (ACPI)".
    pub source: &'static str,
    /// Upper end of the gauge: the GPU's reported limit, else 100 °C.
    pub max_c: f64,
}

/// The hottest available sensor, or None when none reports.
pub fn hottest_sensor() -> Option<Hottest> {
    let t = thermal();
    match (t.gpus.first(), t.zone) {
        (Some(g), z) if z.is_none_or(|z| g.celsius >= z) => Some(Hottest {
            celsius: g.celsius,
            source: "GPU",
            max_c: if g.max_c > 0.0 { g.max_c } else { 100.0 },
        }),
        (_, Some(z)) => Some(Hottest {
            celsius: z,
            source: "Strefa termiczna (ACPI)",
            max_c: 100.0,
        }),
        _ => None,
    }
}
