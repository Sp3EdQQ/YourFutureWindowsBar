//! XInput gamepads (slots 0–3), a port of opentaskbar's `XInputBatteryProvider` (MIT): wireless
//! pads report only a coarse level, shown as words rather than an invented percentage.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

use super::{DeviceKind, Reading, Source};

type GetState = unsafe extern "system" fn(u32, *mut c_void) -> u32;
type GetBattery = unsafe extern "system" fn(u32, u8, *mut [u8; 2]) -> u32;

struct Api {
    get_state: GetState,
    get_battery: GetBattery,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        type Raw = unsafe extern "system" fn() -> isize;
        let lib = LoadLibraryW(w!("xinput1_4.dll")).ok()?;
        let state = GetProcAddress(lib, PCSTR(c"XInputGetState".as_ptr() as *const u8))?;
        let battery = GetProcAddress(lib, PCSTR(c"XInputGetBatteryInformation".as_ptr() as *const u8))?;
        Some(Api {
            get_state: std::mem::transmute::<Raw, GetState>(state),
            get_battery: std::mem::transmute::<Raw, GetBattery>(battery),
        })
    })
    .as_ref()
}

const DEVTYPE_GAMEPAD: u8 = 0x00;
const TYPE_ALKALINE: u8 = 0x02;
const TYPE_NIMH: u8 = 0x03;

/// A coarse level: the meter's value and the words shown for it.
pub fn level(battery_level: u8) -> Option<(i32, &'static str)> {
    Some(match battery_level {
        0 => (10, "Pusta"),
        1 => (20, "Niska"),
        2 => (55, "Średnia"),
        3 => (100, "Pełna"),
        _ => return None,
    })
}

pub fn reading(slot: u32, battery_type: u8, battery_level: u8, now: f64) -> Option<Reading> {
    // Wired, disconnected and unknown pads have no battery to show.
    if slot > 3 || !matches!(battery_type, TYPE_ALKALINE | TYPE_NIMH) {
        return None;
    }
    let (meter, words) = level(battery_level)?;
    Some(Reading {
        id: format!("xinput:slot:{slot}"),
        name: format!("Kontroler Xbox ({})", slot + 1),
        kind: DeviceKind::Gamepad,
        level: meter,
        source: Source::XInput,
        sampled_at: now,
        level_text: Some(words.to_string()),
        ..Reading::default()
    })
}

pub fn probe(now: f64) -> Vec<Reading> {
    let Some(api) = api() else { return Vec::new() };
    let mut out = Vec::new();
    for slot in 0..4u32 {
        // XINPUT_STATE: packet number + XINPUT_GAMEPAD (16 bytes).
        let mut state = [0u8; 16];
        if unsafe { (api.get_state)(slot, state.as_mut_ptr() as *mut c_void) } != 0 {
            continue;
        }
        let mut info = [0u8; 2];
        if unsafe { (api.get_battery)(slot, DEVTYPE_GAMEPAD, &mut info) } != 0 {
            continue;
        }
        out.extend(reading(slot, info[0], info[1], now));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_levels() {
        let r = reading(1, TYPE_NIMH, 1, 0.0).unwrap();
        assert_eq!(
            (r.name.as_str(), r.level, r.level_text.as_deref()),
            ("Kontroler Xbox (2)", 20, Some("Niska"))
        );
        assert!(reading(0, 0x01, 3, 0.0).is_none()); // wired
        assert!(reading(0, TYPE_ALKALINE, 4, 0.0).is_none());
    }
}
