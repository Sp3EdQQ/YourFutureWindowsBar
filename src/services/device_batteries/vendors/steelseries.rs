//! SteelSeries battery reader, a port of opentaskbar's `SteelSeriesBatteryProvider` (MIT): the
//! headset base stations and wireless mice (VID 0x1038) on their vendor collections. One battery
//! request per device, the one opentaskbar sends for that product family:
//!  - Arctis Nova Pro / Nova 7 / Nova 5 / Arctis 7+: 06 B0;
//!  - Arctis 1 / 7 / 9 (2017–2019): 06 18;
//!  - Arctis Pro Wireless: 40 AA;
//!  - Aerox / Prime / Rival wireless mice: D2.
//!
//! opentaskbar's fallback over SteelSeries GG's local web server is left out.

use std::collections::HashSet;

use super::super::{DeviceKind, Reading, Source};
use crate::native::hid::{ERROR_INVALID_PARAMETER, HidInterface, Session};

pub const VENDOR: u16 = 0x1038;
const VENDOR_PAGE: u16 = 0xFFC0;
const MOUSE_PAGE: u16 = 0xFF00;
const STATUS_OFFLINE: u8 = 0x01;
const STATUS_CHARGING: u8 = 0x02;
const STATUS_DISCHARGING: u8 = 0x08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    NovaPro,
    Nova7,
    Nova5,
    Arctis7Legacy,
    ArctisProWireless,
    Mouse,
}

pub fn protocol(product: u16) -> Option<Protocol> {
    Some(match product {
        0x12E0 | 0x12E5 => Protocol::NovaPro,
        0x2202 | 0x2206 | 0x220A | 0x223A | 0x2258 | 0x227E | 0x2266 | 0x226A | 0x220E | 0x2212 | 0x2216 => {
            Protocol::Nova7
        }
        0x2232 | 0x2236 | 0x223E => Protocol::Nova5,
        0x12B3 | 0x12B6 | 0x1260 | 0x12AD | 0x12D5 | 0x12D7 | 0x12C2 => Protocol::Arctis7Legacy,
        0x1290 => Protocol::ArctisProWireless,
        0x1838 | 0x1852 | 0x1858 | 0x185E | 0x1842 | 0x1848 | 0x1830 | 0x172B => Protocol::Mouse,
        _ => return None,
    })
}

fn default_name(product: u16) -> &'static str {
    match product {
        0x12E0 | 0x12E5 => "Arctis Nova Pro Wireless",
        0x2202 | 0x2206 | 0x220A | 0x223A | 0x2258 | 0x227E => "Arctis Nova 7 Wireless",
        0x2266 => "Arctis Nova 3P Wireless",
        0x226A => "Arctis Nova 3X Wireless",
        0x2232 | 0x2236 | 0x223E => "Arctis Nova 5 Wireless",
        0x12B3 | 0x12B6 => "Arctis 1 Wireless",
        0x220E | 0x2212 | 0x2216 => "Arctis 7+ Wireless",
        0x1260 | 0x12AD | 0x12D5 | 0x12D7 => "Arctis 7 Wireless",
        0x12C2 => "Arctis 9 Wireless",
        0x1290 => "Arctis Pro Wireless",
        0x1838 | 0x1852 => "Aerox 3 Wireless",
        0x1858 => "Aerox 5 Wireless",
        0x185E => "Aerox 9 Wireless",
        0x1842 => "Prime Wireless",
        0x1848 => "Prime Mini Wireless",
        0x1830 => "Rival 3 Wireless",
        0x172B => "Rival 650 Wireless",
        _ => "SteelSeries Wireless Headset",
    }
}

pub fn matches(i: &HidInterface) -> bool {
    i.vendor_id == VENDOR
        && protocol(i.product_id).is_some()
        && matches!(i.usage_page, VENDOR_PAGE | MOUSE_PAGE)
        && matches!(i.input_len, 64 | 65)
        && matches!(i.output_len, 64 | 65)
}

pub fn request(p: Protocol, len: usize, zero_report_id: bool) -> Vec<u8> {
    let mut b = vec![0u8; len.max(64)];
    let o = usize::from(zero_report_id);
    match p {
        Protocol::Arctis7Legacy => b[o..o + 2].copy_from_slice(&[0x06, 0x18]),
        Protocol::ArctisProWireless => b[o..o + 2].copy_from_slice(&[0x40, 0xAA]),
        Protocol::Mouse => b[o] = 0xD2,
        _ => b[o..o + 2].copy_from_slice(&[0x06, 0xB0]),
    }
    b
}

fn unframed(raw: &[u8]) -> &[u8] {
    if raw.len() >= 4 && raw[0] == 0x00 && matches!(raw[1], 0x06 | 0x07 | 0x40 | 0xB0 | 0xD2) {
        &raw[1..]
    } else {
        raw
    }
}

pub fn valid(p: Protocol, raw: &[u8]) -> bool {
    let r = unframed(raw);
    match p {
        Protocol::NovaPro => r.len() >= 16 && matches!(r[0], 0x06 | 0x07) && r[1] == 0xB0,
        Protocol::Nova7 | Protocol::Nova5 => r.len() >= 6 && matches!(r[0], 0x06 | 0x07 | 0xB0),
        Protocol::Arctis7Legacy => r.len() >= 4 && r[0] == 0x06 && r[1] == 0x18,
        Protocol::ArctisProWireless => r.len() >= 4 && r[0] == 0x40 && r[1] == 0xAA,
        Protocol::Mouse => r.len() >= 3 && r[0] == 0xD2,
    }
}

fn steps(step: u8, of: u8) -> i32 {
    (step.min(of) as f64 * 100.0 / of as f64).round_ties_even() as i32
}

/// (level, charging, connected, spare battery, kind) from a reply.
pub fn parse(p: Protocol, raw: &[u8]) -> Option<(i32, bool, bool, Option<i32>, DeviceKind)> {
    let r = unframed(raw);
    let head = DeviceKind::Headphones;
    match p {
        Protocol::NovaPro => {
            if r.len() < 16 || !matches!(r[0], 0x06 | 0x07) || r[1] != 0xB0 || r[6] > 8 {
                return None;
            }
            let status = r[15];
            if !matches!(status, STATUS_OFFLINE | STATUS_CHARGING | STATUS_DISCHARGING) {
                return None;
            }
            let spare = (r[7] <= 8).then(|| steps(r[7], 8));
            Some((
                steps(r[6], 8),
                status == STATUS_CHARGING,
                status != STATUS_OFFLINE,
                spare,
                head,
            ))
        }
        Protocol::Nova7 => {
            if r.len() < 4 {
                return None;
            }
            let o = if matches!(r[0], 0x06 | 0x07) && r[1] == 0xB0 {
                2
            } else if r[0] == 0xB0 {
                1
            } else {
                return None;
            };
            let (step, state) = (*r.get(o)?, *r.get(o + 1)?);
            if step > 4 || state > 3 {
                return None;
            }
            Some((steps(step, 4), state == 0x01, state != 0x00, None, head))
        }
        Protocol::Nova5 => {
            if r.len() < 5 || !matches!(r[0], 0x06 | 0x07) || r[1] != 0xB0 {
                return None;
            }
            let (status, level) = (r[2], r[3] as i32);
            if level > 100 || status > 3 {
                return None;
            }
            Some((level, status == 0x01, status != 0x00, None, head))
        }
        Protocol::Arctis7Legacy => {
            if r.len() < 4 || r[0] != 0x06 || r[1] != 0x18 || !(1..=100).contains(&r[2]) {
                return None;
            }
            Some((r[2] as i32, r[3] == 0x01, true, None, head))
        }
        Protocol::ArctisProWireless => {
            if r.len() < 4 || r[0] != 0x40 || r[1] != 0xAA || r[2] > 4 {
                return None;
            }
            let spare = (r[3] <= 4).then(|| steps(r[3], 4));
            Some((steps(r[2], 4), false, r[2] > 0, spare, head))
        }
        Protocol::Mouse => {
            if r.len() < 2 || r[0] != 0xD2 {
                return None;
            }
            let level = (r[1] & 0x7F) as i32;
            if level == 0 || level > 100 {
                return None;
            }
            Some((level, r[1] & 0x80 != 0, true, None, DeviceKind::Mouse))
        }
    }
}

pub fn probe(interfaces: &[HidInterface], now: f64) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for i in interfaces.iter().filter(|i| matches(i)) {
        if seen.contains(&i.product_id) {
            continue;
        }
        let Some(p) = protocol(i.product_id) else { continue };
        let Ok(mut session) = Session::open(&i.path, false) else {
            continue;
        };
        let out_len = (i.output_len as usize).max(64);
        let mut response = vec![0u8; (i.input_len as usize).max(64)];
        let mut result = session.transact(&request(p, out_len, out_len == 65), &mut response, 250, |r| valid(p, r));
        // A 64-byte collection that wants the report id in front.
        if result == Err(ERROR_INVALID_PARAMETER) && out_len == 64 {
            result = session.transact(&request(p, 64, true), &mut response, 250, |r| valid(p, r));
        }
        drop(session);
        let Ok(n) = result else { continue };
        let Some((level, charging, connected, secondary, kind)) = parse(p, &response[..n]) else {
            continue;
        };
        seen.insert(i.product_id);
        let name = if i.product.is_empty() {
            default_name(i.product_id).to_string()
        } else {
            i.product.clone()
        };
        out.push(Reading {
            id: format!("steelseries:{:04X}:{:04X}", i.vendor_id, i.product_id),
            name,
            kind,
            // A base station whose headset is off: no level (the cache keeps the last one).
            level: if connected { level } else { -1 },
            charging,
            source: Source::SteelSeries,
            sampled_at: now,
            secondary,
            ..Reading::default()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies() {
        assert_eq!(&request(Protocol::NovaPro, 64, false)[..3], &[0x06, 0xB0, 0x00]);
        assert_eq!(&request(Protocol::Mouse, 65, true)[..2], &[0x00, 0xD2]);
        assert_eq!(request(Protocol::Arctis7Legacy, 64, false).len(), 64);
        let mut nova = vec![0u8; 64];
        nova[..2].copy_from_slice(&[0x06, 0xB0]);
        nova[6] = 6;
        nova[7] = 8;
        nova[15] = STATUS_CHARGING;
        assert_eq!(
            parse(Protocol::NovaPro, &nova),
            Some((75, true, true, Some(100), DeviceKind::Headphones))
        );
        assert_eq!(
            parse(Protocol::Nova7, &[0x06, 0xB0, 3, 0x02, 0, 0]),
            Some((75, false, true, None, DeviceKind::Headphones))
        );
        assert_eq!(
            parse(Protocol::Mouse, &[0x00, 0xD2, 0x80 | 64, 0]),
            Some((64, true, true, None, DeviceKind::Mouse))
        );
        assert!(!valid(Protocol::ArctisProWireless, &[0x06, 0xB0, 1, 1]));
    }
}
