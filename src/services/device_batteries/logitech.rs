//! Logitech HID++ 2.0 battery reader, a port of opentaskbar's `LogitechBatteryProvider` (MIT).
//! It talks to the receiver's (or a wired device's) vendor collections (VID 0x046D, usage page
//! 0xFF00) and sends only the queries opentaskbar sends, byte for byte, all of them reads:
//!  - IRoot.GetFeature (feature index 0, function 0) to find a feature's index;
//!  - UnifiedBattery 0x1004 function 1 (get status), else BatteryStatus 0x1000 function 0, else
//!    BatteryVoltage 0x1001 function 0;
//!  - DeviceNameType 0x0005 functions 0 (name length), 1 (a slice of the name) and 2 (type).
//!
//! opentaskbar's fallback over G HUB's local WebSocket is left out: the HID path needs no other app.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{DeviceKind, Reading, Source, classify_name};
use crate::native::hid::{HidInterface, Session};

pub const VENDOR: u16 = 0x046D;
const USAGE_PAGE: u16 = 0xFF00;
const SHORT_ID: u8 = 0x10;
const LONG_ID: u8 = 0x11;
const SHORT_LEN: usize = 7;
const LONG_LEN: usize = 20;
const SOFTWARE_ID: u8 = 0x0A;

const FEATURE_DEVICE_NAME_TYPE: u16 = 0x0005;
const FEATURE_BATTERY_STATUS: u16 = 0x1000;
const FEATURE_BATTERY_VOLTAGE: u16 = 0x1001;
const FEATURE_UNIFIED_BATTERY: u16 = 0x1004;

/// The receiver itself (or a wired/Bluetooth device), then the six receiver slots.
const DEVICE_INDICES: [u8; 7] = [0xFF, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
/// How long one collection may be probed (opentaskbar: 850 ms for all of them, which runs out on
/// a PC with two receivers before the second is reached; the queries are the same).
const COLLECTION_BUDGET: Duration = Duration::from_millis(850);
const TRANSACT_MS: u32 = 180;

fn is_short_or_long(len: u16) -> bool {
    len as usize == SHORT_LEN || len as usize == LONG_LEN
}

pub fn matches(i: &HidInterface) -> bool {
    i.vendor_id == VENDOR
        && i.usage_page == USAGE_PAGE
        && (is_short_or_long(i.input_len) || is_short_or_long(i.output_len))
}

fn packet(len: usize) -> Vec<u8> {
    let len = if len == SHORT_LEN { SHORT_LEN } else { LONG_LEN };
    let mut p = vec![0u8; len];
    p[0] = if len == SHORT_LEN { SHORT_ID } else { LONG_ID };
    p
}

/// IRoot (feature index 0) function 0 GetFeature(featureId).
pub fn root_get_feature(device: u8, feature: u16, len: usize) -> Vec<u8> {
    let mut p = packet(len);
    p[1] = device;
    p[2] = 0x00;
    p[3] = SOFTWARE_ID & 0x0F;
    p[4] = (feature >> 8) as u8;
    p[5] = (feature & 0xFF) as u8;
    p
}

pub fn feature_call(device: u8, index: u8, function: u8, param0: u8, len: usize) -> Vec<u8> {
    let mut p = packet(len);
    p[1] = device;
    p[2] = index;
    p[3] = ((function & 0x0F) << 4) | (SOFTWARE_ID & 0x0F);
    p[4] = param0;
    p
}

pub fn is_error(reply: &[u8]) -> bool {
    reply.len() >= 4 && matches!(reply[0], SHORT_ID | LONG_ID) && matches!(reply[2], 0x8F | 0xFF)
}

/// Whether `p` answers `request` (to feature `index`). G HUB and Logi Options+ talk on the same
/// collections and every open handle sees their replies too, so a reply must echo the request's
/// function and software id (an error: its feature index and function), not just its feature index
/// as opentaskbar checks. This only narrows what is accepted; the requests are unchanged.
pub fn answers(request: &[u8], p: &[u8], index: u8) -> bool {
    if p.len() < 5 || !matches!(p[0], SHORT_ID | LONG_ID) || p[1] != request[1] {
        return false;
    }
    if is_error(p) {
        return p[3] == request[2] && p[4] == request[3];
    }
    p[2] == index && p[3] == request[3]
}

fn reply_for(reply: &[u8], device: u8, index: u8) -> bool {
    reply.len() >= 7 && matches!(reply[0], SHORT_ID | LONG_ID) && reply[1] == device && reply[2] == index
}

pub fn parse_root(reply: &[u8], device: u8) -> Option<u8> {
    if reply.len() < 5 || !matches!(reply[0], SHORT_ID | LONG_ID) || reply[1] != device || reply[2] != 0 {
        return None;
    }
    if reply[3] & 0x0F != SOFTWARE_ID & 0x0F {
        return None;
    }
    (reply[4] != 0).then_some(reply[4])
}

/// UnifiedBattery get_status: state of charge, coarse level flags, charging status.
pub fn parse_unified(reply: &[u8], device: u8, index: u8) -> Option<(i32, bool)> {
    if !reply_for(reply, device, index) {
        return None;
    }
    let (soc, coarse, status) = (reply[4] as i32, reply[5], reply[6]);
    let charging = (1..=4).contains(&status);
    let level = if (1..=100).contains(&soc) {
        soc
    } else if coarse != 0 {
        if coarse & 0x08 != 0 {
            90
        } else if coarse & 0x04 != 0 {
            50
        } else if coarse & 0x02 != 0 {
            20
        } else if coarse & 0x01 != 0 {
            5
        } else {
            return None;
        }
    } else if soc == 0 && charging {
        0
    } else {
        return None;
    };
    Some((level, charging))
}

/// BatteryStatus GetBatteryLevelStatus: level, next level, status.
pub fn parse_status(reply: &[u8], device: u8, index: u8) -> Option<(i32, bool)> {
    if !reply_for(reply, device, index) {
        return None;
    }
    let (level, status) = (reply[4] as i32, reply[6]);
    let charging = (1..=4).contains(&status);
    if (1..=100).contains(&level) || (level == 0 && charging) {
        Some((level, charging))
    } else {
        None
    }
}

/// BatteryVoltage GetBatteryVoltage: millivolts and flags, the level estimated from the voltage.
pub fn parse_voltage(reply: &[u8], device: u8, index: u8) -> Option<(i32, bool, i32)> {
    if !reply_for(reply, device, index) {
        return None;
    }
    let mv = ((reply[4] as i32) << 8) | reply[5] as i32;
    if !(2800..=4500).contains(&mv) {
        return None;
    }
    Some((percent_from_mv(mv), reply[6] & 0x80 != 0, mv))
}

/// A Li-ion discharge curve: 3500 mV 0 %, 3700 mV 20 %, 3950 mV 75 %, 4180 mV 100 %.
pub fn percent_from_mv(mv: i32) -> i32 {
    let lerp = |from: i32, span: f64, base: i32, width: f64, lo: i32, hi: i32| {
        (base + ((mv - from) as f64 * width / span).round_ties_even() as i32).clamp(lo, hi)
    };
    if mv >= 4180 {
        100
    } else if mv <= 3500 {
        0
    } else if mv < 3700 {
        lerp(3500, 200.0, 0, 20.0, 0, 20)
    } else if mv < 3950 {
        lerp(3700, 250.0, 20, 55.0, 20, 75)
    } else {
        lerp(3950, 230.0, 75, 25.0, 75, 100)
    }
}

pub fn kind_of_type(device_type: u8) -> DeviceKind {
    match device_type {
        0..=2 => DeviceKind::Keyboard,
        3 | 4 => DeviceKind::Mouse,
        5 | 6 => DeviceKind::Gamepad,
        7 => DeviceKind::Speaker,
        8 | 9 => DeviceKind::Headphones,
        _ => DeviceKind::Generic,
    }
}

/// opentaskbar's name rules for a Logitech device the protocol did not type.
pub fn classify(name: &str) -> DeviceKind {
    let k = classify_name(name, "");
    if k != DeviceKind::Generic {
        return k;
    }
    let has = |w: &str| name.to_lowercase().contains(&w.to_lowercase());
    if has("PRO X") && !has("Superlight") && (has("2") || has("Wireless")) {
        return DeviceKind::Headphones;
    }
    if ["G733", "G535", "G435", "G935", "Astro"].iter().any(|w| has(w)) {
        return DeviceKind::Headphones;
    }
    if ["G915", "G715", "G515", "MX Keys", "MX Mechanical", "PRO X TKL"]
        .iter()
        .any(|w| has(w))
    {
        return DeviceKind::Keyboard;
    }
    DeviceKind::Mouse
}

struct Slot<'a> {
    session: &'a mut Session,
    device: u8,
    len: usize,
    response_len: usize,
}

impl Slot<'_> {
    fn transact(&mut self, request: &[u8], index: u8) -> Option<Vec<u8>> {
        let mut response = vec![0u8; self.response_len];
        let n = self
            .session
            .transact(request, &mut response, TRANSACT_MS, |p| answers(request, p, index))
            .ok()?;
        response.truncate(n);
        if std::env::var_os("WINDOWSBAR_RS_HIDPP_TRACE").is_some() {
            elog!(
                "[hid++] {:02X?} -> {:02X?}",
                &request[..7.min(request.len())],
                &response
            );
        }
        (!is_error(&response)).then_some(response)
    }

    fn feature_index(&mut self, feature: u16) -> Option<u8> {
        let request = root_get_feature(self.device, feature, self.len);
        let reply = self.transact(&request, 0x00)?;
        parse_root(&reply, self.device)
    }

    fn call(&mut self, index: u8, function: u8, param0: u8) -> Option<Vec<u8>> {
        let request = feature_call(self.device, index, function, param0, self.len);
        self.transact(&request, index)
    }

    /// (level, charging, millivolts) from the first battery feature the device has.
    fn battery(&mut self) -> Option<(i32, bool, Option<i32>)> {
        let d = self.device;
        if let Some(i) = self.feature_index(FEATURE_UNIFIED_BATTERY)
            && let Some((level, charging)) = self.call(i, 0x01, 0).and_then(|r| parse_unified(&r, d, i))
        {
            return Some((level, charging, None));
        }
        if let Some(i) = self.feature_index(FEATURE_BATTERY_STATUS)
            && let Some((level, charging)) = self.call(i, 0x00, 0).and_then(|r| parse_status(&r, d, i))
        {
            return Some((level, charging, None));
        }
        let i = self.feature_index(FEATURE_BATTERY_VOLTAGE)?;
        let (level, charging, mv) = self.call(i, 0x00, 0).and_then(|r| parse_voltage(&r, d, i))?;
        Some((level, charging, Some(mv)))
    }

    fn name_and_kind(&mut self) -> (Option<String>, DeviceKind) {
        let Some(i) = self.feature_index(FEATURE_DEVICE_NAME_TYPE) else {
            return (None, DeviceKind::Generic);
        };
        let mut name = None;
        if let Some(reply) = self.call(i, 0x00, 0).filter(|r| r.len() >= 5) {
            let total = (reply[4] as usize).min(64);
            let mut bytes = Vec::with_capacity(total);
            while bytes.len() < total {
                let Some(slice) = self.call(i, 0x01, bytes.len() as u8).filter(|r| r.len() > 4) else {
                    break;
                };
                let take = (slice.len() - 4).min(total - bytes.len());
                if take == 0 {
                    break;
                }
                let chunk = &slice[4..4 + take];
                match chunk.iter().position(|&b| b == 0) {
                    Some(end) => {
                        bytes.extend_from_slice(&chunk[..end]);
                        break;
                    }
                    None => bytes.extend_from_slice(chunk),
                }
            }
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            if !text.is_empty() {
                name = Some(text);
            }
        }
        let kind = self
            .call(i, 0x02, 0)
            .filter(|r| r.len() >= 5)
            .map_or(DeviceKind::Generic, |r| kind_of_type(r[4]));
        (name, kind)
    }
}

/// The devices behind one receiver (or one wired device): its collections in turn, long first.
fn probe_receiver(collections: &[&HidInterface], now: f64) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for i in collections {
        let len = if is_short_or_long(i.output_len) {
            i.output_len as usize
        } else if is_short_or_long(i.input_len) {
            i.input_len as usize
        } else {
            LONG_LEN
        };
        let Ok(mut session) = Session::open(&i.path, false) else {
            continue;
        };
        let start = Instant::now();
        for device in DEVICE_INDICES {
            if start.elapsed() >= COLLECTION_BUDGET || session.is_closed() {
                break;
            }
            if seen.contains(&device) {
                continue;
            }
            let mut slot = Slot {
                session: &mut session,
                device,
                len,
                response_len: (i.input_len as usize).max(len),
            };
            let Some((level, charging, mv)) = slot.battery() else {
                continue;
            };
            let (queried, typed) = slot.name_and_kind();
            let name = queried
                .or_else(|| (!i.product.is_empty()).then(|| i.product.clone()))
                .unwrap_or_else(|| "Logitech Wireless".into());
            let kind = if typed != DeviceKind::Generic {
                typed
            } else {
                classify(&name)
            };
            seen.insert(device);
            out.push(Reading {
                id: format!("logitech:{:04X}:{device:02X}", i.product_id),
                name,
                kind,
                level,
                charging,
                source: Source::Logitech,
                sampled_at: now,
                voltage_mv: mv,
                ..Reading::default()
            });
        }
        // The session closes here, right after this collection's queries.
    }
    out
}

/// Every Logitech device that answers on the HID++ collections, with its battery. Receivers are
/// asked side by side (a request to an empty slot of one waits out its timeout), the collections of
/// one receiver one after another, as opentaskbar does.
pub fn probe(interfaces: &[HidInterface], now: f64) -> Vec<Reading> {
    let mut matching: Vec<&HidInterface> = interfaces.iter().filter(|i| matches(i)).collect();
    matching.sort_by_key(|i| std::cmp::Reverse(i.output_len));
    let mut receivers: Vec<(u16, Vec<&HidInterface>)> = Vec::new();
    for i in matching {
        match receivers.iter_mut().find(|(pid, _)| *pid == i.product_id) {
            Some((_, list)) => list.push(i),
            None => receivers.push((i.product_id, vec![i])),
        }
    }
    std::thread::scope(|scope| {
        let jobs: Vec<_> = receivers
            .iter()
            .map(|(_, list)| scope.spawn(move || probe_receiver(list, now)))
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_match_opentaskbar() {
        assert_eq!(
            root_get_feature(0x01, 0x1004, 20),
            [
                0x11, 0x01, 0x00, 0x0A, 0x10, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(
            root_get_feature(0xFF, 0x0005, 7),
            [0x10, 0xFF, 0x00, 0x0A, 0x00, 0x05, 0x00]
        );
        assert_eq!(feature_call(0x02, 0x06, 0x01, 0, 7), [0x10, 0x02, 0x06, 0x1A, 0, 0, 0]);
        assert_eq!(
            feature_call(0x01, 0x03, 0x01, 0x10, 7),
            [0x10, 0x01, 0x03, 0x1A, 0x10, 0, 0]
        );
    }

    #[test]
    fn parses_replies() {
        assert_eq!(parse_root(&[0x11, 0x01, 0x00, 0x0A, 0x06, 0, 0], 0x01), Some(0x06));
        assert_eq!(parse_root(&[0x11, 0x01, 0x00, 0x0B, 0x06, 0, 0], 0x01), None);
        assert!(is_error(&[0x10, 0x01, 0x8F, 0x00, 0x05, 0x08, 0]));
        // Our status request, another app's capabilities reply, then ours.
        let request = feature_call(0x01, 0x06, 0x01, 0, 20);
        assert!(!answers(&request, &[0x11, 0x01, 0x06, 0x01, 0x0F, 0, 0], 0x06));
        assert!(answers(&request, &[0x11, 0x01, 0x06, 0x1A, 59, 0x04, 0], 0x06));
        assert!(answers(&request, &[0x11, 0x01, 0xFF, 0x06, 0x1A, 0x05, 0], 0x06));
        assert!(!answers(&request, &[0x11, 0x01, 0xFF, 0x07, 0x1A, 0x05, 0], 0x06));
        assert!(answers(
            &root_get_feature(0xFF, 0x1004, 7),
            &[0x10, 0xFF, 0x8F, 0x00, 0x0A, 0x01, 0],
            0x00
        ));
        // 78 %, discharging.
        assert_eq!(
            parse_unified(&[0x11, 0x01, 0x06, 0x1A, 78, 0x04, 0x00], 0x01, 0x06),
            Some((78, false))
        );
        // No state of charge, "good" coarse level, charging.
        assert_eq!(
            parse_unified(&[0x11, 0x01, 0x06, 0x1A, 0, 0x04, 0x01], 0x01, 0x06),
            Some((50, true))
        );
        assert_eq!(
            parse_status(&[0x11, 0x01, 0x05, 0x0A, 40, 20, 0], 0x01, 0x05),
            Some((40, false))
        );
        assert_eq!(
            parse_voltage(&[0x11, 0x01, 0x07, 0x0A, 0x0F, 0x6E, 0x80], 0x01, 0x07),
            Some((75, true, 3950))
        );
        assert_eq!(percent_from_mv(3700), 20);
        assert_eq!(percent_from_mv(4200), 100);
        assert_eq!(classify("G502 X LIGHTSPEED"), DeviceKind::Mouse);
        assert_eq!(classify("G733 Gaming Headset"), DeviceKind::Headphones);
        assert_eq!(classify("MX Keys S"), DeviceKind::Keyboard);
    }

    /// The Logitech devices of this machine (needs the hardware). Read-only queries.
    #[test]
    #[ignore]
    fn reads_the_devices() {
        let interfaces = crate::native::hid::enumerate(|v, _| v == VENDOR);
        let start = Instant::now();
        for r in probe(&interfaces, 0.0) {
            eprintln!(
                "{} {:?} {}% charging {} mv {:?} ({})",
                r.name, r.kind, r.level, r.charging, r.voltage_mv, r.id
            );
        }
        eprintln!("{} ms", start.elapsed().as_millis());
    }
}
