//! Corsair battery reader, a port of opentaskbar's `CorsairBatteryProvider` (MIT), VID 0x1B1C:
//!  - Bragi devices (usage page 0xFF42): "get property" (0x02) of property 0x0F (battery level,
//!    per mille) and 0x10 (charging status), asked of the sub-device endpoint 0x09, then the host
//!    endpoint 0x08;
//!  - older wireless headsets (usage page 0xFFC2): C9 64.
//!
//! Only these reads are sent.

use std::collections::HashSet;

use super::super::{DeviceKind, Reading, Source, classify_name};
use crate::native::hid::{HidInterface, Session};

pub const VENDOR: u16 = 0x1B1C;
const BRAGI_PAGE: u16 = 0xFF42;
const LEGACY_PAGE: u16 = 0xFFC2;
const HOST: u8 = 0x08;
const SUB_DEVICE: u8 = 0x09;
const GET_PROPERTY: u8 = 0x02;
const BATTERY_LEVEL: u16 = 0x000F;
const BATTERY_STATUS: u16 = 0x0010;
const LEGACY_COMMAND: u8 = 0xC9;
const LEGACY_SUB: u8 = 0x64;

pub fn matches(i: &HidInterface) -> bool {
    i.vendor_id == VENDOR
        && matches!(i.usage_page, BRAGI_PAGE | LEGACY_PAGE)
        && matches!(i.input_len, 64 | 65)
        && matches!(i.output_len, 64 | 65)
}

pub fn get_property(endpoint: u8, property: u16, len: usize) -> Vec<u8> {
    let len = len.max(64);
    let mut p = vec![0u8; len];
    let o = usize::from(len == 65);
    p[o] = endpoint;
    p[o + 1] = GET_PROPERTY;
    p[o + 2] = (property & 0xFF) as u8;
    p[o + 3] = (property >> 8) as u8;
    p
}

pub fn legacy_request(len: usize) -> Vec<u8> {
    let len = len.max(64);
    let mut p = vec![0u8; len];
    let o = usize::from(len == 65);
    p[o] = LEGACY_COMMAND;
    p[o + 1] = LEGACY_SUB;
    p
}

fn unframed(raw: &[u8]) -> &[u8] {
    if raw.len() >= 7
        && raw[0] == 0x00
        && (matches!(raw[1], HOST | SUB_DEVICE | LEGACY_COMMAND) || (raw[1] == 0x00 && raw[2] == GET_PROPERTY))
    {
        &raw[1..]
    } else {
        raw
    }
}

/// [endpoint, 0x02, status 0x00, value lo, value hi, …]
pub fn valid_property(raw: &[u8]) -> bool {
    let r = unframed(raw);
    r.len() >= 6 && r[1] == GET_PROPERTY && r[2] == 0x00
}

pub fn parse_level(raw: &[u8]) -> Option<i32> {
    let r = unframed(raw);
    if !valid_property(r) {
        return None;
    }
    let permille = r[3] as i32 | ((r[4] as i32) << 8);
    (1..=1000)
        .contains(&permille)
        .then(|| ((permille as f64 / 10.0).round_ties_even() as i32).clamp(1, 100))
}

pub fn parse_charging(raw: &[u8]) -> Option<bool> {
    let r = unframed(raw);
    (valid_property(r) && r[3] <= 4).then(|| matches!(r[3], 1 | 2))
}

pub fn valid_legacy(raw: &[u8]) -> bool {
    let r = unframed(raw);
    r.len() >= 5 && r[0] == LEGACY_COMMAND && r[1] == LEGACY_SUB
}

pub fn parse_legacy(raw: &[u8]) -> Option<(i32, bool)> {
    let r = unframed(raw);
    if !valid_legacy(r) {
        return None;
    }
    let level = (r[4] & 0x7F) as i32;
    let charging = r[4] & 0x80 != 0 || matches!(r[2], 0x02 | 0x04 | 0x05);
    (1..=100).contains(&level).then_some((level, charging))
}

pub fn classify(name: &str) -> DeviceKind {
    let k = classify_name(name, "");
    if k != DeviceKind::Generic {
        return k;
    }
    let has = |w: &str| name.to_lowercase().contains(&w.to_lowercase());
    if ["Virtuoso", "HS80", "HS70", "HS65", "HS55", "Void"]
        .iter()
        .any(|w| has(w))
    {
        DeviceKind::Headphones
    } else if ["K65", "K70", "K100"].iter().any(|w| has(w)) {
        DeviceKind::Keyboard
    } else {
        DeviceKind::Mouse
    }
}

pub fn probe(interfaces: &[HidInterface], now: f64) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for i in interfaces.iter().filter(|i| matches(i)) {
        if seen.contains(&i.product_id) {
            continue;
        }
        let Ok(mut session) = Session::open(&i.path, false) else {
            continue;
        };
        let (out_len, in_len) = ((i.output_len as usize).max(64), (i.input_len as usize).max(64));
        let name = if i.product.is_empty() {
            "Corsair Wireless".to_string()
        } else {
            i.product.trim().to_string()
        };
        let id = format!("corsair:{:04X}:{:04X}", i.vendor_id, i.product_id);
        let mut found: Option<(i32, bool, DeviceKind)> = None;
        if i.usage_page == BRAGI_PAGE {
            for endpoint in [SUB_DEVICE, HOST] {
                let mut level = vec![0u8; in_len];
                let Some(percent) = session
                    .transact(
                        &get_property(endpoint, BATTERY_LEVEL, out_len),
                        &mut level,
                        220,
                        valid_property,
                    )
                    .ok()
                    .and_then(|n| parse_level(&level[..n]))
                else {
                    continue;
                };
                let mut status = vec![0u8; in_len];
                let charging = session
                    .transact(
                        &get_property(endpoint, BATTERY_STATUS, out_len),
                        &mut status,
                        180,
                        valid_property,
                    )
                    .ok()
                    .and_then(|n| parse_charging(&status[..n]))
                    .unwrap_or(false);
                found = Some((percent, charging, classify(&name)));
                break;
            }
        } else {
            let mut reply = vec![0u8; in_len];
            found = session
                .transact(&legacy_request(out_len), &mut reply, 220, valid_legacy)
                .ok()
                .and_then(|n| parse_legacy(&reply[..n]))
                .map(|(level, charging)| (level, charging, DeviceKind::Headphones));
        }
        drop(session);
        if let Some((level, charging, kind)) = found {
            seen.insert(i.product_id);
            out.push(Reading {
                id,
                name,
                kind,
                level,
                charging,
                source: Source::Corsair,
                sampled_at: now,
                ..Reading::default()
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies() {
        assert_eq!(
            &get_property(SUB_DEVICE, BATTERY_LEVEL, 64)[..5],
            &[0x09, 0x02, 0x0F, 0x00, 0x00]
        );
        assert_eq!(
            &get_property(HOST, BATTERY_STATUS, 65)[..5],
            &[0x00, 0x08, 0x02, 0x10, 0x00]
        );
        assert_eq!(&legacy_request(64)[..3], &[0xC9, 0x64, 0x00]);
        // 785 per mille: 78.5 rounds to even, as opentaskbar's Math.Round.
        assert_eq!(parse_level(&[0x09, 0x02, 0x00, 0x11, 0x03, 0, 0]), Some(78));
        assert_eq!(parse_charging(&[0x00, 0x09, 0x02, 0x00, 0x01, 0, 0, 0]), Some(true));
        assert_eq!(parse_legacy(&[0xC9, 0x64, 0x01, 0x00, 0x80 | 55, 0]), Some((55, true)));
    }
}
