//! Batteries of wireless devices (mice, keyboards, headsets, gamepads), a port of opentaskbar's
//! `WirelessBatteryAggregator` and its providers (MIT):
//!  - Bluetooth: the battery Windows keeps on the PnP device nodes (DEVPKEY), and the BLE GATT
//!    Battery Service for LE devices whose nodes have none (`bluetooth.rs`);
//!  - vendor HID protocols over the USB receivers: Logitech HID++ 2.0, Razer, SteelSeries, Corsair,
//!    HyperX (each in its own file, sending only opentaskbar's battery and status queries);
//!  - XInput gamepads (coarse levels).
//!
//! Every reader runs on its own worker; the results are merged on the UI thread: duplicates (the
//! same device through two paths) collapse to the better source, a device that stops answering stays
//! for 30 minutes marked stale, and a single implausible drop is held back until a second reading
//! confirms it. The last readings are kept in `device-batteries.json` next to the config, so a
//! restart shows them (stale) at once.

pub mod bluetooth;
pub mod logitech;
pub mod vendors;
pub mod xinput;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::native::hid::{HidInterface, enumerate};
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::rt::{self, TimerId};
use crate::services::clock::now_ms;
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceKind {
    #[default]
    Generic,
    Headphones,
    Mouse,
    Keyboard,
    Speaker,
    Watch,
    Phone,
    Gamepad,
}

impl DeviceKind {
    /// The kind in a tip ("mysz").
    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::Generic => "urządzenie",
            DeviceKind::Headphones => "słuchawki",
            DeviceKind::Mouse => "mysz",
            DeviceKind::Keyboard => "klawiatura",
            DeviceKind::Speaker => "głośnik",
            DeviceKind::Watch => "zegarek",
            DeviceKind::Phone => "telefon",
            DeviceKind::Gamepad => "kontroler",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    #[default]
    Bluetooth,
    BluetoothGatt,
    Logitech,
    Razer,
    SteelSeries,
    Corsair,
    HyperX,
    XInput,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Bluetooth => "Bluetooth",
            Source::BluetoothGatt => "BLE GATT",
            Source::Logitech => "HID++",
            Source::Razer => "Razer",
            Source::SteelSeries => "SteelSeries",
            Source::Corsair => "Corsair",
            Source::HyperX => "HyperX",
            Source::XInput => "XInput",
        }
    }

    /// Which reading wins when two sources see the same device (lower is better).
    fn priority(self) -> u8 {
        match self {
            Source::SteelSeries => 0,
            Source::Logitech => 2,
            Source::Razer | Source::HyperX | Source::Corsair => 3,
            Source::Bluetooth => 5,
            Source::BluetoothGatt => 6,
            Source::XInput => 7,
        }
    }

    /// Readers that only read what Windows already has (no HID request to a device).
    pub fn passive(self) -> bool {
        matches!(self, Source::Bluetooth | Source::BluetoothGatt | Source::XInput)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    /// 0–100; -1 when unknown.
    pub level: i32,
    pub charging: bool,
    /// The device stopped answering: this is its last reading.
    pub stale: bool,
    pub source: Source,
    /// Epoch ms of the reading.
    pub sampled_at: f64,
    /// A coarse level instead of a percentage ("Niska"), from XInput.
    pub level_text: Option<String>,
    /// A second battery: a headset base station's spare.
    pub secondary: Option<i32>,
    pub voltage_mv: Option<i32>,
}

impl Reading {
    fn has_level(&self) -> bool {
        self.level >= 0 || self.level_text.is_some()
    }
}

/// opentaskbar's `ClassifyNode`: the type from the name's words, then the Bluetooth profile UUIDs.
pub fn classify_name(name: &str, instance_id: &str) -> DeviceKind {
    let text = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&[
        "hands-free",
        "headset",
        "headphone",
        "earbud",
        "stereo",
        "audio gateway",
    ]) {
        return DeviceKind::Headphones;
    }
    if has(&["mouse", "trackball"]) {
        return DeviceKind::Mouse;
    }
    if has(&["keyboard", "keypad"]) {
        return DeviceKind::Keyboard;
    }
    if has(&["gamepad", "controller", "joystick"]) {
        return DeviceKind::Gamepad;
    }
    if has(&["speaker"]) {
        return DeviceKind::Speaker;
    }
    if has(&["watch"]) {
        return DeviceKind::Watch;
    }
    if has(&["phone"]) {
        return DeviceKind::Phone;
    }
    let id = instance_id.to_lowercase();
    // HFP, A2DP and the audio distribution profile are headset profiles.
    if ["0000111e", "0000110b", "0000110d"].iter().any(|u| id.contains(u)) {
        return DeviceKind::Headphones;
    }
    DeviceKind::Generic
}

// ---------------------------------------------------------------- merging (WirelessBatteryAggregator)

const STALE_MS: f64 = 30.0 * 60_000.0;
const OUTLIER_DROP: i32 = 25;
const OUTLIER_FLOOR: i32 = 25;
const MAX_CACHE: usize = 64;

fn normalize_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn better(existing: &Reading, candidate: &Reading) -> bool {
    if existing.has_level() != candidate.has_level() {
        return candidate.has_level();
    }
    if existing.stale != candidate.stale {
        return !candidate.stale;
    }
    candidate.source.priority() < existing.source.priority()
}

fn merged(primary: &Reading, secondary: &Reading) -> Reading {
    Reading {
        secondary: primary.secondary.or(secondary.secondary),
        voltage_mv: primary.voltage_mv.or(secondary.voltage_mv),
        ..primary.clone()
    }
}

fn name_counts(readings: &[Reading]) -> HashMap<(Source, String), usize> {
    let mut counts = HashMap::new();
    for r in readings {
        let n = normalize_name(&r.name);
        if !n.is_empty() {
            *counts.entry((r.source, n)).or_insert(0) += 1;
        }
    }
    counts
}

/// The identity of a device across sources: its name, unless two devices of one source share it.
fn key_of(r: &Reading, counts: &HashMap<(Source, String), usize>, has_id_key: bool) -> String {
    let n = normalize_name(&r.name);
    let id = r.id.trim().to_lowercase();
    if !n.is_empty() {
        let collides = counts.get(&(r.source, n.clone())).is_some_and(|c| *c > 1);
        if (collides || has_id_key) && !id.is_empty() {
            return format!("src:{:?}:id:{id}", r.source);
        }
        return format!("name:{n}");
    }
    format!("id:{id}")
}

/// One reading per device: the same id of one source, then the same name across sources.
pub fn deduplicate(readings: Vec<Reading>) -> Vec<Reading> {
    let mut by_id: Vec<Reading> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for r in readings {
        let id = r.id.trim().to_lowercase();
        if !id.is_empty() {
            let key = format!("{:?}:{id}", r.source);
            if let Some(&at) = index.get(&key) {
                let existing = &by_id[at];
                by_id[at] = if better(existing, &r) {
                    merged(&r, existing)
                } else {
                    merged(existing, &r)
                };
                continue;
            }
            index.insert(key, by_id.len());
        }
        by_id.push(r);
    }
    let counts = name_counts(&by_id);
    let mut out: Vec<(String, Reading)> = Vec::new();
    for r in by_id {
        let key = key_of(&r, &counts, false);
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, existing)) => {
                *existing = if better(existing, &r) {
                    merged(&r, existing)
                } else {
                    merged(existing, &r)
                };
            }
            None => out.push((key, r)),
        }
    }
    out.into_iter().map(|(_, r)| r).collect()
}

/// The readings remembered between polls (and restarts), by device key.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<String, Reading>,
    pending_drop: HashMap<String, i32>,
}

impl Cache {
    /// Merges fresh readings into the cache: returns what to show and whether the cache changed.
    pub fn merge(&mut self, fresh: Vec<Reading>, now: f64) -> (Vec<Reading>, bool) {
        let counts = name_counts(&fresh);
        let mut changed = false;
        let mut active = HashSet::new();
        let mut out = Vec::new();
        for r in &fresh {
            let id_key = format!("src:{:?}:id:{}", r.source, r.id.trim().to_lowercase());
            let key = key_of(r, &counts, self.entries.contains_key(&id_key));
            active.insert(key.clone());
            if r.has_level() {
                let live = Reading {
                    stale: false,
                    ..r.clone()
                };
                // A single drop of 25 points or more from above 25 % waits for a second reading.
                if live.level_text.is_none()
                    && let Some(prev) = self.entries.get(&key).cloned()
                    && prev.level > OUTLIER_FLOOR
                    && prev.level - live.level >= OUTLIER_DROP
                {
                    let confirmed = self
                        .pending_drop
                        .get(&key)
                        .is_some_and(|pending| prev.level - pending >= OUTLIER_DROP);
                    if confirmed {
                        self.pending_drop.remove(&key);
                        changed |= self.put(&key, live.clone());
                        out.push(live);
                    } else {
                        self.pending_drop.insert(key.clone(), live.level);
                        let held = Reading {
                            charging: live.charging,
                            stale: false,
                            sampled_at: live.sampled_at,
                            secondary: live.secondary.or(prev.secondary),
                            ..prev
                        };
                        changed |= self.put(&key, held.clone());
                        out.push(held);
                    }
                    continue;
                }
                self.pending_drop.remove(&key);
                changed |= self.put(&key, live.clone());
                out.push(live);
                continue;
            }
            // No level this time: keep the last one (stale) rather than showing 0 %.
            if let Some(cached) = self.entries.get(&key)
                && now - cached.sampled_at <= STALE_MS
            {
                out.push(Reading {
                    charging: r.charging,
                    stale: true,
                    secondary: r.secondary.or(cached.secondary),
                    ..cached.clone()
                });
            }
        }
        let active_ids: HashSet<(Source, String)> = fresh
            .iter()
            .map(|r| (r.source, r.id.trim().to_lowercase()))
            .filter(|(_, id)| !id.is_empty())
            .collect();
        let mut expired = Vec::new();
        for (key, cached) in &self.entries {
            if now - cached.sampled_at > STALE_MS {
                expired.push(key.clone());
                continue;
            }
            if active.contains(key) {
                continue;
            }
            // The same device under a newer key: drop the old one rather than show a ghost.
            if active_ids.contains(&(cached.source, cached.id.trim().to_lowercase())) {
                expired.push(key.clone());
                continue;
            }
            out.push(Reading {
                charging: false,
                stale: true,
                ..cached.clone()
            });
        }
        for key in expired {
            self.entries.remove(&key);
            self.pending_drop.remove(&key);
            changed = true;
        }
        out.sort_by(|a, b| {
            (
                a.stale,
                a.charging,
                if a.level >= 0 { a.level } else { 101 },
                a.source.priority(),
            )
                .cmp(&(
                    b.stale,
                    b.charging,
                    if b.level >= 0 { b.level } else { 101 },
                    b.source.priority(),
                ))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        (out, changed)
    }

    fn put(&mut self, key: &str, r: Reading) -> bool {
        let changed = self.entries.get(key).is_none_or(|p| {
            p.level != r.level
                || p.charging != r.charging
                || p.secondary != r.secondary
                || p.name != r.name
                || p.level_text != r.level_text
        });
        self.entries.insert(key.to_string(), r);
        changed
    }

    fn load(&mut self, json: &str, now: f64) {
        let Ok(map) = serde_json::from_str::<HashMap<String, Reading>>(json) else {
            return;
        };
        for (key, r) in map {
            if self.entries.len() >= MAX_CACHE {
                break;
            }
            let valid = !key.trim().is_empty()
                && r.sampled_at <= now + 60_000.0
                && now - r.sampled_at <= STALE_MS
                && (-1..=100).contains(&r.level)
                && r.has_level();
            if valid {
                self.entries.insert(key, r);
            }
        }
    }

    fn json(&self) -> String {
        serde_json::to_string(&self.entries).unwrap_or_default()
    }
}

// ---------------------------------------------------------------- the service

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceBatteries {
    /// True once a poll finished.
    pub ready: bool,
    pub devices: Vec<Reading>,
    /// Epoch ms of the last poll.
    pub updated: f64,
}

/// How often the readers run unless a widget asks for less (ms), and the fastest allowed.
pub const DEFAULT_EVERY_MS: u64 = 60_000;
const TICK_MS: u64 = 15_000;
/// Windows sends a burst of device-node changes per device; one poll follows them.
const DEVICE_CHANGE_DEBOUNCE_MS: u64 = 1500;
const DEVICE_CHANGE_COOLDOWN_MS: f64 = 10_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Wants {
    pub every_ms: u64,
    /// Only the passive readers (no HID request).
    pub passive: bool,
}

thread_local! {
    pub static DEVICE_BATTERIES: Store<DeviceBatteries> = Store::default();
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
    static POLLER: OnceCell<Poller> = const { OnceCell::new() };
    static USERS: RefCell<HashMap<u64, Rc<dyn Fn() -> Wants>>> = RefCell::new(HashMap::new());
    static NEXT_USER: Cell<u64> = const { Cell::new(1) };
    static BUSY_SINCE: Cell<Option<f64>> = const { Cell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static LAST_POLL: Cell<f64> = const { Cell::new(0.0) };
    static LAST_DEVICE_CHANGE: Cell<f64> = const { Cell::new(0.0) };
}

pub fn device_batteries() -> DeviceBatteries {
    DEVICE_BATTERIES.with(|d| d.get().clone())
}

fn cache_path() -> std::path::PathBuf {
    crate::config::config_dir().join("device-batteries.json")
}

/// What the users of the service ask for together: the shortest interval, and HID requests unless
/// every user wants passive reading only.
fn wants() -> Wants {
    let all: Vec<Wants> = USERS
        .with(|u| u.borrow().values().cloned().collect::<Vec<_>>())
        .iter()
        .map(|w| w())
        .collect();
    Wants {
        every_ms: all.iter().map(|w| w.every_ms).min().unwrap_or(DEFAULT_EVERY_MS),
        passive: !all.is_empty() && all.iter().all(|w| w.passive),
    }
}

type Job = fn(&[HidInterface], f64) -> Vec<Reading>;
/// Whether a reader wants a vendor id's collections.
type VendorTest = fn(u16) -> bool;

/// The readers that talk to HID collections, with the vendor ids they need.
fn hid_readers() -> Vec<(Job, VendorTest)> {
    vec![
        (logitech::probe, |v| v == logitech::VENDOR),
        (vendors::razer::probe, |v| v == vendors::razer::VENDOR),
        (vendors::steelseries::probe, |v| v == vendors::steelseries::VENDOR),
        (vendors::corsair::probe, |v| v == vendors::corsair::VENDOR),
        (vendors::hyperx::probe, vendors::hyperx::is_vendor),
    ]
}

/// The readers of one poll, merged when the last is back.
struct Gather {
    generation: u64,
    results: RefCell<Vec<Reading>>,
    left: Cell<usize>,
}

impl Gather {
    fn add(&self, batch: Vec<Reading>) {
        self.results.borrow_mut().extend(batch);
        self.left.set(self.left.get() - 1);
        if self.left.get() == 0 && GENERATION.with(|g| g.get()) == self.generation {
            BUSY_SINCE.with(|b| b.set(None));
            apply(std::mem::take(&mut *self.results.borrow_mut()));
        }
    }
}

/// A reader on a worker; a panicking reader counts as one that found nothing.
fn spawn_reader(gather: &Rc<Gather>, job: impl FnOnce() -> Vec<Reading> + Send + 'static) {
    gather.left.set(gather.left.get() + 1);
    let g = gather.clone();
    rt::spawn(
        move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_default(),
        move |batch| g.add(batch),
    );
}

/// Runs every reader on its own worker and merges their results when the last one is back. A
/// poll still running after 30 s (a driver that never answers) is given up.
pub fn poll_now() {
    let now = now_ms();
    if BUSY_SINCE.with(|b| b.get()).is_some_and(|since| now - since < 30_000.0) {
        return;
    }
    BUSY_SINCE.with(|b| b.set(Some(now)));
    LAST_POLL.with(|l| l.set(now));
    let generation = GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    let passive = wants().passive;
    // One slot for this function itself, released at its end, so no reader finishes the poll early.
    let gather = Rc::new(Gather {
        generation,
        results: RefCell::default(),
        left: Cell::new(1),
    });
    spawn_reader(&gather, move || bluetooth::read(now));
    spawn_reader(&gather, move || xinput::probe(now));
    if !passive {
        // One enumeration for every vendor (metadata only), then each vendor on its own worker.
        gather.left.set(gather.left.get() + 1);
        let g = gather.clone();
        rt::spawn(
            || {
                let wanted: Vec<VendorTest> = hid_readers().iter().map(|(_, v)| *v).collect();
                std::panic::catch_unwind(|| enumerate(|vid, _| wanted.iter().any(|w| w(vid)))).unwrap_or_default()
            },
            move |interfaces: Vec<HidInterface>| {
                let interfaces = std::sync::Arc::new(interfaces);
                for (job, vendor) in hid_readers() {
                    if interfaces.iter().any(|i| vendor(i.vendor_id)) {
                        let list = interfaces.clone();
                        spawn_reader(&g, move || job(&list, now));
                    }
                }
                g.add(Vec::new());
            },
        );
    }
    gather.add(Vec::new());
}

/// The cache, read from disk the first time.
fn with_cache<R>(now: f64, f: impl FnOnce(&mut Cache) -> R) -> R {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let cache = c.get_or_insert_with(|| {
            let mut cache = Cache::default();
            if let Ok(json) = std::fs::read_to_string(cache_path()) {
                cache.load(&json, now);
            }
            cache
        });
        f(cache)
    })
}

fn apply(fresh: Vec<Reading>) {
    let now = now_ms();
    let fresh = deduplicate(fresh);
    let (devices, changed) = with_cache(now, |cache| {
        let (devices, changed) = cache.merge(fresh, now);
        (devices, changed.then(|| cache.json()))
    });
    if let Some(json) = changed {
        rt::spawn_detached(move || {
            let path = cache_path();
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        });
    }
    DEVICE_BATTERIES.with(|d| {
        d.update_if_changed(|d| {
            d.devices = devices;
            d.ready = true;
            d.updated = now;
        })
    });
}

/// Until the first poll is back (the receivers take a second or two), the last readings of the
/// previous run, marked stale.
fn show_cached() {
    if device_batteries().ready || !device_batteries().devices.is_empty() {
        return;
    }
    let now = now_ms();
    let devices = with_cache(now, |cache| {
        let mut list: Vec<Reading> = cache
            .entries
            .values()
            .map(|r| Reading {
                stale: true,
                ..r.clone()
            })
            .collect();
        list.sort_by_key(|r| r.name.to_lowercase());
        list
    });
    if !devices.is_empty() {
        DEVICE_BATTERIES.with(|d| d.update_if_changed(|d| d.devices = devices));
    }
}

fn tick() {
    let due = now_ms() - LAST_POLL.with(|l| l.get()) >= wants().every_ms as f64 - 1000.0;
    if due {
        poll_now();
    }
}

/// The batteries while acquired, polled at `wants().every_ms` (and after a device comes or goes).
/// `wants` is asked again at every tick, so a changed setting applies without a remount.
pub fn device_batteries_poller(wants: impl Fn() -> Wants + 'static) -> Unsub {
    let id = NEXT_USER.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    USERS.with(|u| u.borrow_mut().insert(id, Rc::new(wants)));
    show_cached();
    // A new user may want sooner polls: start over from now.
    LAST_POLL.with(|l| l.set(0.0));
    let release = POLLER.with(|p| p.get_or_init(|| Poller::new(TICK_MS, false, |_| tick())).acquire());
    let timer: Rc<Cell<Option<TimerId>>> = Rc::default();
    let t = timer.clone();
    let off = on_shell_event(move |e| {
        if !matches!(e, ShellEvent::DeviceNodes | ShellEvent::Resume) {
            return;
        }
        rt::clear_slot(&t);
        t.set(Some(rt::set_timeout(DEVICE_CHANGE_DEBOUNCE_MS, || {
            let now = now_ms();
            if now - LAST_DEVICE_CHANGE.with(|l| l.get()) < DEVICE_CHANGE_COOLDOWN_MS {
                return;
            }
            LAST_DEVICE_CHANGE.with(|l| l.set(now));
            poll_now();
        })));
    });
    Box::new(move || {
        rt::clear_slot(&timer);
        off();
        release();
        USERS.with(|u| u.borrow_mut().remove(&id));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(id: &str, name: &str, level: i32, source: Source, at: f64) -> Reading {
        Reading {
            id: id.into(),
            name: name.into(),
            level,
            source,
            sampled_at: at,
            ..Reading::default()
        }
    }

    #[test]
    fn classifies_names() {
        assert_eq!(classify_name("WH-1000XM4 Hands-Free AG", ""), DeviceKind::Headphones);
        assert_eq!(classify_name("MX Master 3 Mouse", ""), DeviceKind::Mouse);
        assert_eq!(classify_name("Xbox Wireless Controller", ""), DeviceKind::Gamepad);
        assert_eq!(
            classify_name("Pixel", "BTHENUM\\{0000111e-0000-1000-8000-00805f9b34fb}"),
            DeviceKind::Headphones
        );
        assert_eq!(classify_name("Pixel", ""), DeviceKind::Generic);
    }

    #[test]
    fn deduplicates_by_name() {
        let out = deduplicate(vec![
            reading("bt:1", "Arctis Nova 7", 40, Source::Bluetooth, 1.0),
            reading("ss:1", "Arctis  Nova 7", 50, Source::SteelSeries, 1.0),
            reading("logitech:C547:01", "G502 X LIGHTSPEED", 78, Source::Logitech, 1.0),
        ]);
        assert_eq!(out.len(), 2);
        let nova = out.iter().find(|r| r.name.starts_with("Arctis")).unwrap();
        assert_eq!((nova.source, nova.level), (Source::SteelSeries, 50));
    }

    #[test]
    fn keeps_stale_and_holds_drops() {
        let mut cache = Cache::default();
        let t = 1_000_000.0;
        let (out, changed) = cache.merge(vec![reading("a", "Mouse", 80, Source::Logitech, t)], t);
        assert!(changed && out[0].level == 80 && !out[0].stale);
        // A single 60-point drop is held back…
        let (out, _) = cache.merge(vec![reading("a", "Mouse", 20, Source::Logitech, t + 1.0)], t + 1.0);
        assert_eq!(out[0].level, 80);
        // …and accepted when the next reading confirms it.
        let (out, _) = cache.merge(vec![reading("a", "Mouse", 19, Source::Logitech, t + 2.0)], t + 2.0);
        assert_eq!(out[0].level, 19);
        // Gone: shown stale for 30 minutes, then dropped.
        let (out, _) = cache.merge(Vec::new(), t + 60_000.0);
        assert!(out[0].stale && out[0].level == 19);
        let (out, changed) = cache.merge(Vec::new(), t + 31.0 * 60_000.0);
        assert!(out.is_empty() && changed);
    }

    #[test]
    fn cache_round_trip() {
        let mut cache = Cache::default();
        let t = 5_000_000.0;
        cache.merge(vec![reading("a", "Mouse", 64, Source::Logitech, t)], t);
        let mut loaded = Cache::default();
        loaded.load(&cache.json(), t + 1000.0);
        let (out, _) = loaded.merge(Vec::new(), t + 1000.0);
        assert_eq!((out[0].level, out[0].stale), (64, true));
        let mut old = Cache::default();
        old.load(&cache.json(), t + STALE_MS + 1.0);
        assert!(old.merge(Vec::new(), t + STALE_MS + 1.0).0.is_empty());
    }
}
