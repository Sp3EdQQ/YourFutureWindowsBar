//! HyperX battery reader, a port of opentaskbar's `HyperXBatteryProvider` (MIT): the headsets and
//! mice it knows by vendor and product id (HP 0x03F0, Kingston 0x0951), each asked with its
//! family's battery request and nothing else:
//!  - HP Cloud headsets: 66 89;
//!  - Kingston Cloud (2.4 GHz dongles): 21 FF 05;
//!  - Pulsefire mice: 04 03.

use std::collections::HashSet;

use super::super::{DeviceKind, Reading, Source};
use crate::native::hid::{HidInterface, Session};

pub const HP: u16 = 0x03F0;
pub const KINGSTON: u16 = 0x0951;

pub fn is_vendor(v: u16) -> bool {
    v == HP || v == KINGSTON
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    HpCloud,
    KingstonCloud,
    Pulsefire,
}

/// (default name, kind, family) of a supported product.
pub fn profile(vendor: u16, product: u16) -> Option<(&'static str, DeviceKind, Family)> {
    let head = DeviceKind::Headphones;
    let mouse = DeviceKind::Mouse;
    Some(match (vendor, product) {
        (HP, 0x05B7) | (HP, 0x0C9D) => ("HyperX Cloud III Wireless", head, Family::HpCloud),
        (HP, 0x098D) | (KINGSTON, 0x1743) => ("HyperX Cloud Alpha Wireless", head, Family::HpCloud),
        (HP, 0x018B) => ("HyperX Cloud II Wireless", head, Family::HpCloud),
        (HP, 0x0696) => ("HyperX Cloud II Core Wireless", head, Family::HpCloud),
        (KINGSTON, 0x1718) => ("HyperX Cloud II Wireless", head, Family::KingstonCloud),
        (KINGSTON, 0x16C4) => ("HyperX Cloud Flight Wireless", head, Family::KingstonCloud),
        (KINGSTON, 0x16EA) => ("HyperX Cloud Flight S", head, Family::KingstonCloud),
        (HP, 0x0D93) => ("HyperX Cloud Stinger 2 Wireless", head, Family::HpCloud),
        (KINGSTON, 0x1733) => ("HyperX Cloud Stinger Core Wireless", head, Family::KingstonCloud),
        (HP, 0x02B8) | (HP, 0x0F8E) => ("HyperX Pulsefire Haste 2 Wireless", mouse, Family::Pulsefire),
        (KINGSTON, 0x16E1) => ("HyperX Pulsefire Dart Wireless", mouse, Family::Pulsefire),
        _ => return None,
    })
}

pub fn matches(i: &HidInterface) -> bool {
    profile(i.vendor_id, i.product_id).is_some()
        && matches!(i.usage_page, 0xFF00 | 0xFF13 | 0xFF90 | 0xFFC0)
        && (20..=65).contains(&i.input_len)
        && (20..=65).contains(&i.output_len)
}

pub fn request(f: Family, len: usize) -> Vec<u8> {
    let mut p = vec![0u8; len.clamp(20, 65)];
    match f {
        Family::HpCloud => p[..2].copy_from_slice(&[0x66, 0x89]),
        Family::KingstonCloud => p[..3].copy_from_slice(&[0x21, 0xFF, 0x05]),
        Family::Pulsefire => p[..2].copy_from_slice(&[0x04, 0x03]),
    }
    p
}

fn unframed(raw: &[u8]) -> &[u8] {
    if raw.len() >= 6 && raw[0] == 0x00 && matches!(raw[1], 0x66 | 0x21 | 0x04) {
        &raw[1..]
    } else {
        raw
    }
}

pub fn valid(f: Family, raw: &[u8]) -> bool {
    let r = unframed(raw);
    match f {
        Family::HpCloud => r.len() >= 6 && r[0] == 0x66 && r[1] == 0x89,
        Family::KingstonCloud => r.len() >= 8 && r[0] == 0x21 && r[1] == 0xFF && r[2] == 0x05,
        Family::Pulsefire => r.len() >= 6 && r[0] == 0x04 && r[1] == 0x03,
    }
}

pub fn parse(f: Family, raw: &[u8]) -> Option<(i32, bool)> {
    let r = unframed(raw);
    if !valid(f, r) {
        return None;
    }
    match f {
        Family::HpCloud | Family::Pulsefire => {
            let (level, state) = (r[4] as i32, r[5]);
            if level > 100 || state > 2 || (level == 0 && state != 1) {
                return None;
            }
            Some((level, state == 1))
        }
        Family::KingstonCloud => {
            let level = if (1..=100).contains(&r[7]) { r[7] } else { r[3] } as i32;
            (1..=100).contains(&level).then_some((level, r[4] == 1))
        }
    }
}

pub fn probe(interfaces: &[HidInterface], now: f64) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for i in interfaces.iter().filter(|i| matches(i)) {
        let Some((default_name, kind, family)) = profile(i.vendor_id, i.product_id) else {
            continue;
        };
        if seen.contains(&(i.vendor_id, i.product_id)) {
            continue;
        }
        let Ok(mut session) = Session::open(&i.path, false) else {
            continue;
        };
        let mut reply = vec![0u8; (i.input_len as usize).max(20)];
        let result = session.transact(
            &request(family, (i.output_len as usize).max(20)),
            &mut reply,
            240,
            |r| valid(family, r),
        );
        drop(session);
        let Some((level, charging)) = result.ok().and_then(|n| parse(family, &reply[..n])) else {
            continue;
        };
        seen.insert((i.vendor_id, i.product_id));
        out.push(Reading {
            id: format!("hyperx:{:04X}:{:04X}", i.vendor_id, i.product_id),
            name: if i.product.is_empty() {
                default_name.to_string()
            } else {
                i.product.trim().to_string()
            },
            kind,
            level,
            charging,
            source: Source::HyperX,
            sampled_at: now,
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
        assert_eq!(&request(Family::KingstonCloud, 20)[..4], &[0x21, 0xFF, 0x05, 0x00]);
        assert_eq!(request(Family::HpCloud, 64).len(), 64);
        assert_eq!(parse(Family::HpCloud, &[0x66, 0x89, 0, 0, 87, 1]), Some((87, true)));
        assert_eq!(parse(Family::Pulsefire, &[0x04, 0x03, 0, 0, 0, 0]), None);
        assert_eq!(
            parse(Family::KingstonCloud, &[0x21, 0xFF, 0x05, 60, 0, 0, 0, 0]),
            Some((60, false))
        );
        assert!(profile(HP, 0x02B8).is_some() && profile(HP, 0x1234).is_none());
    }
}
