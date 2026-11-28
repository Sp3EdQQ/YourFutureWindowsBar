//! Razer battery reader, a port of opentaskbar's `RazerBatteryProvider` (MIT): the 90-byte feature
//! report protocol (VID 0x1532), command class 0x07 (power), command 0x80 (battery level) and 0x84
//! (charging status). Both are reads; nothing else is sent.

use std::collections::HashSet;

use super::super::{DeviceKind, Reading, Source, classify_name};
use crate::native::hid::{HidInterface, Session};

pub const VENDOR: u16 = 0x1532;
const PAYLOAD: usize = 90;
/// Report id 0x00, then the 90-byte payload.
const FRAMED: usize = 91;
const STATUS_NEW: u8 = 0x00;
const STATUS_OK: u8 = 0x02;
const CLASS_POWER: u8 = 0x07;
const GET_BATTERY: u8 = 0x80;
const GET_CHARGING: u8 = 0x84;
const TRANSACTION_IDS: [u8; 5] = [0x1F, 0x3F, 0xFF, 0x7F, 0x00];

pub fn matches(i: &HidInterface) -> bool {
    i.vendor_id == VENDOR && i.feature_len as usize >= PAYLOAD
}

/// XOR of bytes 2..=87 of the payload.
pub fn crc(payload: &[u8]) -> u8 {
    if payload.len() < PAYLOAD {
        return 0;
    }
    payload[2..=87].iter().fold(0, |c, b| c ^ b)
}

pub fn command(id: u8, transaction: u8, framed: bool) -> Vec<u8> {
    let mut p = vec![0u8; PAYLOAD];
    p[0] = STATUS_NEW;
    p[1] = transaction;
    p[5] = 0x02; // data size
    p[6] = CLASS_POWER;
    p[7] = id;
    p[88] = crc(&p);
    if !framed {
        return p;
    }
    let mut f = vec![0u8; FRAMED];
    f[1..].copy_from_slice(&p);
    f
}

fn payload(raw: &[u8]) -> &[u8] {
    if raw.len() >= FRAMED && raw[0] == 0x00 && matches!(raw[1], 0x00..=0x03) {
        return &raw[1..1 + PAYLOAD];
    }
    if raw.len() >= PAYLOAD { &raw[..PAYLOAD] } else { raw }
}

/// The reply's first argument (byte 9) when it answers `id` successfully with a valid checksum.
pub fn parse(raw: &[u8], id: u8) -> Option<u8> {
    let p = payload(raw);
    (p.len() >= PAYLOAD && p[0] == STATUS_OK && p[6] == CLASS_POWER && p[7] == id && p[88] == crc(p)).then(|| p[9])
}

fn query(session: &Session, id: u8, transaction: u8, len: usize) -> Option<u8> {
    let mut request = command(id, transaction, len >= FRAMED);
    request.resize(len.max(request.len()), 0);
    session.set_feature(&request).ok()?;
    std::thread::sleep(std::time::Duration::from_millis(15));
    let mut response = vec![0u8; len];
    session.get_feature(&mut response).ok()?;
    parse(&response, id)
}

pub fn classify(name: &str) -> DeviceKind {
    let k = classify_name(name, "");
    if k != DeviceKind::Generic {
        return k;
    }
    let has = |w: &str| name.to_lowercase().contains(&w.to_lowercase());
    if ["BlackShark", "Barracuda", "Kraken", "Kaira"].iter().any(|w| has(w)) {
        DeviceKind::Headphones
    } else if ["BlackWidow", "DeathStalker", "Huntsman", "Pro Type"]
        .iter()
        .any(|w| has(w))
    {
        DeviceKind::Keyboard
    } else if has("Wolverine") {
        DeviceKind::Gamepad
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
        // Feature reports only: no read/write access unless the driver needs it.
        let Ok(session) = Session::open(&i.path, true) else {
            continue;
        };
        let len = (i.feature_len as usize).max(FRAMED);
        for transaction in TRANSACTION_IDS {
            let Some(raw) = query(&session, GET_BATTERY, transaction, len).filter(|b| *b != 0) else {
                continue;
            };
            let charging = query(&session, GET_CHARGING, transaction, len).is_some_and(|c| c != 0);
            let name = if i.product.is_empty() {
                "Razer Wireless".to_string()
            } else {
                i.product.clone()
            };
            seen.insert(i.product_id);
            out.push(Reading {
                id: format!("razer:{:04X}:{:04X}", i.vendor_id, i.product_id),
                kind: classify(&name),
                name,
                level: (raw as f64 * 100.0 / 255.0).round().clamp(0.0, 100.0) as i32,
                charging,
                source: Source::Razer,
                sampled_at: now,
                ..Reading::default()
            });
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_parses() {
        let c = command(GET_BATTERY, 0x1F, true);
        assert_eq!(c.len(), 91);
        assert_eq!(&c[..9], &[0x00, 0x00, 0x1F, 0, 0, 0, 0x02, 0x07, 0x80]);
        // Checksum over payload bytes 2..=87: 0x02 ^ 0x07 ^ 0x80.
        assert_eq!(c[89], 0x02 ^ 0x07 ^ 0x80);
        let mut reply = command(GET_BATTERY, 0x1F, false);
        reply[0] = STATUS_OK;
        reply[9] = 0xC0;
        reply[88] = crc(&reply);
        assert_eq!(parse(&reply, GET_BATTERY), Some(0xC0));
        assert_eq!(parse(&reply, GET_CHARGING), None);
        assert_eq!(classify("Razer BlackShark V2 Pro"), DeviceKind::Headphones);
        assert_eq!(classify("Razer Viper Ultimate"), DeviceKind::Mouse);
    }
}
