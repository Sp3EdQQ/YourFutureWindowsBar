//! Night Light on and off, as the quick settings button switches it: the state Windows keeps in its
//! CloudStore (a CompactBinary record under HKCU), which the shell watches and applies. A port of
//! opentaskbar's `Services/Interop/NightLightControl.cs` (MIT): the store is private to Windows, so
//! only records of the recognised shape are rewritten, and everything else is left alone. The
//! schedule and the strength live in another value and are never touched.

use super::registry::{read_user_binary, write_user_binary};

/// The key whose `Data` value holds the state (watched as `WatchId::NightLight`).
pub const STATE_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate";

const STORE_HEADER: usize = 16;
const ENVELOPE_PREFIX: [u8; 10] = [0x43, 0x42, 1, 0, 0x0A, 2, 1, 0, 0x2A, 6];
const PAYLOAD_PREFIX: [u8; 3] = [0x2A, 0x2B, 0x0E];
const BOND_HEADER: [u8; 4] = [0x43, 0x42, 1, 0];
const EMPTY_ENVELOPE: [u8; 13] = [0x43, 0x42, 1, 0, 0x0A, 2, 1, 0, 0x2A, 0x2A, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    on: bool,
    usable: bool,
    modified: u64,
    explicit_usable: bool,
    header: usize,
}

fn take(data: &mut &[u8], prefix: &[u8]) -> bool {
    if data.starts_with(prefix) {
        *data = &data[prefix.len()..];
        true
    } else {
        false
    }
}

fn read_varint(data: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    while shift < 64 && !data.is_empty() {
        let next = data[0];
        *data = &data[1..];
        if shift == 63 && next > 1 {
            return None;
        }
        value |= u64::from(next & 0x7f) << shift;
        if next < 0x80 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn parse(data: &[u8]) -> Option<State> {
    let header = if data.len() >= STORE_HEADER && data.starts_with(&[2, 0, 0, 0]) {
        STORE_HEADER
    } else {
        0
    };
    let mut envelope = &data[header..];
    if envelope == EMPTY_ENVELOPE {
        return Some(State {
            on: false,
            usable: true,
            modified: 0,
            explicit_usable: false,
            header,
        });
    }
    if !take(&mut envelope, &ENVELOPE_PREFIX) {
        return None;
    }
    let modified = read_varint(&mut envelope)?;
    if modified > i64::MAX as u64 - 2 || !take(&mut envelope, &PAYLOAD_PREFIX) {
        return None;
    }
    let length = read_varint(&mut envelope)?;
    if envelope.len() < 3 || length != (envelope.len() - 3) as u64 || envelope[envelope.len() - 3..] != [0, 0, 0] {
        return None;
    }
    let mut payload = &envelope[..envelope.len() - 3];
    if !take(&mut payload, &BOND_HEADER) {
        return None;
    }
    let on = take(&mut payload, &[0x10, 0]);
    if take(&mut payload, &[0xD0, 0x0A]) {
        read_varint(&mut payload)?;
    }
    if take(&mut payload, &[0xC6, 0x14]) {
        read_varint(&mut payload)?;
    }
    let explicit_usable = take(&mut payload, &[0xC2, 0x1E]);
    let mut usable = true;
    if explicit_usable {
        let (&flag, rest) = payload.split_first()?;
        if flag > 1 {
            return None;
        }
        usable = flag == 1;
        payload = rest;
    }
    (payload == [0]).then_some(State {
        on,
        usable,
        modified,
        explicit_usable,
        header,
    })
}

/// FILETIME (100 ns since 1601) and Unix seconds of a moment given in Unix milliseconds.
fn filetime(unix_ms: u64) -> u64 {
    unix_ms * 10_000 + 116_444_736_000_000_000
}

fn encode(original: &[u8], state: State, on: bool, unix_ms: u64) -> Vec<u8> {
    let mut payload = BOND_HEADER.to_vec();
    if on {
        // Field 0: running.
        payload.extend_from_slice(&[0x10, 0]);
    }
    // A manual change, and when it happened.
    payload.extend_from_slice(&[0xD0, 0x0A, 2, 0xC6, 0x14]);
    write_varint(&mut payload, filetime(unix_ms));
    if state.explicit_usable {
        payload.extend_from_slice(&[0xC2, 0x1E, 1]);
    }
    payload.push(0);

    let mut out = original[..state.header].to_vec();
    out.extend_from_slice(&ENVELOPE_PREFIX);
    write_varint(&mut out, (unix_ms / 1000).max(state.modified + 2));
    out.extend_from_slice(&PAYLOAD_PREFIX);
    write_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(&payload);
    out.extend_from_slice(&[0, 0, 0]);
    out
}

/// Whether Night Light is on, from a stored record; None for a shape it does not know.
pub fn decode_state(data: &[u8]) -> Option<bool> {
    parse(data).filter(|s| s.usable).map(|s| s.on)
}

/// The record with Night Light turned `on` (the same bytes when it already is), or None when the
/// record is not one it may rewrite.
pub fn encode_change(data: &[u8], on: bool, unix_ms: u64) -> Option<Vec<u8>> {
    let state = parse(data).filter(|s| s.usable)?;
    Some(if state.on == on {
        data.to_vec()
    } else {
        encode(data, state, on, unix_ms)
    })
}

/// Night Light's state now; None when this PC keeps no record of it (no supported display) or
/// its shape is unknown.
pub fn read_night_light() -> Option<bool> {
    decode_state(&read_user_binary(STATE_KEY, "Data")?)
}

/// Switches Night Light; false when the record is missing, unknown or cannot be written.
pub fn set_night_light(on: bool) -> bool {
    let Some(data) = read_user_binary(STATE_KEY, "Data") else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let Some(next) = encode_change(&data, on, now) else {
        return false;
    };
    next == data || write_user_binary(STATE_KEY, "Data", &next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_764_243_000_000;

    fn record(header: bool, on: bool) -> Vec<u8> {
        let mut base = if header {
            vec![2, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9]
        } else {
            Vec::new()
        };
        base.extend_from_slice(&EMPTY_ENVELOPE);
        if on {
            encode_change(&base, true, NOW - 60_000).unwrap()
        } else {
            base
        }
    }

    #[test]
    fn reads_and_switches() {
        for header in [false, true] {
            let off = record(header, false);
            assert_eq!(decode_state(&off), Some(false));
            let on = encode_change(&off, true, NOW).unwrap();
            assert_eq!(decode_state(&on), Some(true));
            // The store's header is kept as it was.
            if header {
                assert_eq!(&on[..16], &off[..16]);
            }
            // Turned off again: a newer record that reads as off.
            let back = encode_change(&on, false, NOW + 1000).unwrap();
            assert_eq!(decode_state(&back), Some(false));
            assert_ne!(back, on);
            // Asking for the state it already has changes nothing.
            assert_eq!(encode_change(&back, false, NOW + 2000).unwrap(), back);
        }
    }

    #[test]
    fn modified_time_always_moves_forward() {
        let off = record(false, false);
        let on = encode_change(&off, true, NOW).unwrap();
        let first = parse(&on).unwrap().modified;
        // A clock set back still writes a newer record than the one stored.
        let back = encode_change(&on, false, NOW - 3_600_000).unwrap();
        assert_eq!(parse(&back).unwrap().modified, first + 2);
    }

    #[test]
    fn keeps_explicit_usable_flag() {
        // A record carrying the "usable" field (C2 1E 01) keeps it when rewritten.
        let mut payload = BOND_HEADER.to_vec();
        payload.extend_from_slice(&[0xD0, 0x0A, 2, 0xC6, 0x14]);
        write_varint(&mut payload, filetime(NOW));
        payload.extend_from_slice(&[0xC2, 0x1E, 1, 0]);
        let mut data = ENVELOPE_PREFIX.to_vec();
        write_varint(&mut data, NOW / 1000);
        data.extend_from_slice(&PAYLOAD_PREFIX);
        write_varint(&mut data, payload.len() as u64);
        data.extend_from_slice(&payload);
        data.extend_from_slice(&[0, 0, 0]);
        assert_eq!(decode_state(&data), Some(false));
        let on = encode_change(&data, true, NOW + 5000).unwrap();
        let s = parse(&on).unwrap();
        assert!(s.on && s.explicit_usable && s.usable);
        // Not usable (C2 1E 00): neither read nor written.
        let last = data.len() - 5;
        data[last] = 0;
        assert_eq!(decode_state(&data), None);
        assert_eq!(encode_change(&data, true, NOW), None);
    }

    #[test]
    fn refuses_unknown_shapes() {
        assert_eq!(decode_state(&[]), None);
        assert_eq!(decode_state(&[1, 2, 3, 4]), None);
        let mut bad = encode_change(&record(false, false), true, NOW).unwrap();
        // A broken trailer: left alone.
        let n = bad.len();
        bad[n - 1] = 1;
        assert_eq!(decode_state(&bad), None);
        assert_eq!(encode_change(&bad, false, NOW), None);
    }

    #[test]
    fn varints() {
        for v in [0u64, 1, 127, 128, 300, 16_384, u32::MAX as u64, i64::MAX as u64] {
            let mut out = Vec::new();
            write_varint(&mut out, v);
            let mut slice = &out[..];
            assert_eq!(read_varint(&mut slice), Some(v));
            assert!(slice.is_empty());
        }
        let mut truncated: &[u8] = &[0x80, 0x80];
        assert_eq!(read_varint(&mut truncated), None);
    }

    /// Live, read-only: what this PC's record says.
    #[test]
    #[ignore]
    fn reads_live_state() {
        println!("Night Light: {:?}", read_night_light());
        if let Some(data) = read_user_binary(STATE_KEY, "Data") {
            println!("{} bytes: {:02x?}", data.len(), &data[..data.len().min(48)]);
        }
    }
}
