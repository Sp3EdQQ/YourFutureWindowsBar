//! The Wi-Fi and Bluetooth radios, switched as quick settings switches them: through
//! `Windows.Devices.Radios` (RequestAccessAsync, GetRadiosAsync, SetStateAsync), as opentaskbar's
//! quick settings widget does. The calls block on WinRT: run them on the worker pool.
//!
//! The radios found are kept (they are agile WinRT objects) with a StateChanged handler each, so a
//! change made anywhere (quick settings, airplane mode, a driver) reaches the dock.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::core::IInspectable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioType {
    Wifi,
    Bluetooth,
}

/// Why a change did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioError {
    /// Windows refused (the app has no access to the radios, or the user denied it).
    Denied,
    /// No radio of that kind can be switched (none, or one held off by a switch or airplane mode).
    Unavailable,
    /// Windows accepted the change but the radio did not get there in time.
    Failed,
}

/// Each radio type's state: on, off, or None when there is no radio of it that can be switched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RadioStates {
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
}

struct Kept {
    radio: Radio,
    token: EventRegistrationToken,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

fn kind_of(t: RadioType) -> RadioKind {
    match t {
        RadioType::Wifi => RadioKind::WiFi,
        RadioType::Bluetooth => RadioKind::Bluetooth,
    }
}

/// On when any radio of the kind is on, off when one is off, else None (disabled or absent).
fn power(radios: &[Radio], kind: RadioKind) -> Option<bool> {
    let states: Vec<RadioState> = radios
        .iter()
        .filter(|r| r.Kind().is_ok_and(|k| k == kind))
        .filter_map(|r| r.State().ok())
        .collect();
    if states.contains(&RadioState::On) {
        Some(true)
    } else if states.contains(&RadioState::Off) {
        Some(false)
    } else {
        None
    }
}

fn kept_radios() -> Vec<Radio> {
    KEPT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|k| k.radio.clone())
        .collect()
}

/// The states of the kept radios.
pub fn radio_states() -> RadioStates {
    let radios = kept_radios();
    RadioStates {
        wifi: power(&radios, RadioKind::WiFi),
        bluetooth: power(&radios, RadioKind::Bluetooth),
    }
}

/// Whether radios were found (a radio still starting at boot shows up on a later look).
pub fn radios_found() -> bool {
    !KEPT.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

fn access() -> Result<(), RadioError> {
    let status = Radio::RequestAccessAsync()
        .and_then(|op| op.get())
        .map_err(|_| RadioError::Denied)?;
    if status == RadioAccessStatus::Allowed {
        Ok(())
    } else {
        Err(RadioError::Denied)
    }
}

/// Finds the Wi-Fi and Bluetooth radios (asking for access first, which unpackaged apps need) and
/// keeps them, calling `changed` from WinRT's threads when one of them changes state.
pub fn load_radios(changed: impl Fn() + Send + Sync + Clone + 'static) -> Result<RadioStates, RadioError> {
    access()?;
    let found = Radio::GetRadiosAsync()
        .and_then(|op| op.get())
        .map_err(|_| RadioError::Unavailable)?;
    let radios: Vec<Radio> = found
        .into_iter()
        .filter(|r| {
            r.Kind()
                .is_ok_and(|k| k == RadioKind::WiFi || k == RadioKind::Bluetooth)
        })
        .collect();
    let mut kept = Vec::new();
    for radio in radios {
        let changed = changed.clone();
        let handler = TypedEventHandler::<Radio, IInspectable>::new(move |_, _| {
            changed();
            Ok(())
        });
        let token = radio.StateChanged(&handler).unwrap_or_default();
        kept.push(Kept { radio, token });
    }
    let old = std::mem::replace(&mut *KEPT.lock().unwrap_or_else(|e| e.into_inner()), kept);
    unhook(old);
    Ok(radio_states())
}

fn unhook(kept: Vec<Kept>) {
    for k in kept {
        if k.token.Value != 0 {
            let _ = k.radio.RemoveStateChanged(k.token);
        }
    }
}

/// Lets the radios go (no one shows them any more).
pub fn release_radios() {
    let old = std::mem::take(&mut *KEPT.lock().unwrap_or_else(|e| e.into_inner()));
    unhook(old);
}

/// Turns the kind's radios on or off and waits (up to 8 s) until they are: Windows' "allowed" only
/// means it may change them; the driver applies it later, or may override it.
pub fn set_radio(t: RadioType, on: bool) -> Result<(), RadioError> {
    access()?;
    let kind = kind_of(t);
    let target = if on { RadioState::On } else { RadioState::Off };
    let radios: Vec<Radio> = kept_radios()
        .into_iter()
        .filter(|r| r.Kind().is_ok_and(|k| k == kind))
        .filter(|r| r.State().is_ok_and(|s| s == RadioState::On || s == RadioState::Off))
        .collect();
    if radios.is_empty() {
        return Err(RadioError::Unavailable);
    }
    for radio in &radios {
        if radio.State().is_ok_and(|s| s == target) {
            continue;
        }
        let status = radio
            .SetStateAsync(target)
            .and_then(|op| op.get())
            .map_err(|_| RadioError::Failed)?;
        if status != RadioAccessStatus::Allowed {
            return Err(RadioError::Denied);
        }
    }
    let confirmed = || {
        radios.iter().all(|r| {
            r.State()
                .is_ok_and(|s| s == target || (!on && s == RadioState::Disabled))
        })
    };
    let until = Instant::now() + Duration::from_secs(8);
    while !confirmed() {
        if Instant::now() > until {
            return Err(RadioError::Failed);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live, read-only: the radios this PC has and their states.
    #[test]
    #[ignore]
    fn lists_radios_live() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let states = load_radios(|| {});
        println!("{states:?}");
        for r in kept_radios() {
            println!("{:?} {:?} {:?}", r.Name(), r.Kind(), r.State());
        }
        release_radios();
    }
}
