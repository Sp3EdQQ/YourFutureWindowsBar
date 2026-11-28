//! Bluetooth batteries, a port of opentaskbar's `BluetoothBatteryWidget.ReadLiveBluetoothBatteriesAsync`
//! and `BleGattBatteryProvider` (MIT), through WinRT on a worker (MTA):
//!  - PnP: every device node's battery property (DEVPKEY_Bluetooth_Battery, the value Windows'
//!    Bluetooth settings show) grouped by container, then each container's association endpoint
//!    looked up by id for its connection state, category and appearance. Enumerating the endpoints
//!    instead would start a 30 s discovery scan.
//!  - BLE GATT: the Battery Service (0x180F, level 0x2A19) of connected LE devices whose nodes have
//!    no battery property, read from Windows' cache (BluetoothCacheMode.Cached), at most six.
//!
//! Both only read what Windows has; nothing is written to a device.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::GenericAttributeProfile::GattCommunicationStatus;
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind};
use windows::Foundation::Collections::{IIterable, IMapView};
use windows::Foundation::{AsyncStatus, IAsyncOperation, IPropertyValue, PropertyType};
use windows::Storage::Streams::DataReader;
use windows::core::{GUID, HSTRING, IInspectable, Interface, RuntimeType};

use super::{DeviceKind, Reading, Source, classify_name};

const BATTERY_LEVEL: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
const BATTERY_LIFE: &str = "System.Devices.BatteryLife";
const CONTAINER: &str = "System.Devices.ContainerId";
const AEP_ID: &str = "System.Devices.Aep.AepId";
const PRESENT: &str = "System.Devices.Present";
const DEVPKEY_PRESENT: &str = "{540b947e-8b40-45bc-a8a2-6a0b894cbda2} 5";
const LAST_ARRIVAL: &str = "{83da6326-97a6-4088-9453-a1923f573b29} 102";
const CONNECTED: &str = "System.Devices.Aep.IsConnected";
const CATEGORY: &str = "System.Devices.Aep.Category";
const APPEARANCE: &str = "System.Devices.Aep.Bluetooth.Le.Appearance";

const BATTERY_SERVICE: GUID = GUID::from_u128(0x0000180f_0000_1000_8000_00805f9b34fb);
const BATTERY_LEVEL_CHARACTERISTIC: GUID = GUID::from_u128(0x00002a19_0000_1000_8000_00805f9b34fb);
const MAX_GATT_DEVICES: usize = 6;

/// The result of a WinRT operation, or None when it fails or takes longer than `ms` (then it is
/// cancelled): a worker never waits forever on a radio.
fn wait<T: RuntimeType + 'static>(op: windows::core::Result<IAsyncOperation<T>>, ms: u64) -> Option<T> {
    let op = op.ok()?;
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        match op.Status().ok()? {
            AsyncStatus::Completed => return op.GetResults().ok(),
            AsyncStatus::Started if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            AsyncStatus::Started => {
                let _ = op.Cancel();
                return None;
            }
            _ => return None,
        }
    }
}

fn names(keys: &[&str]) -> Option<IIterable<HSTRING>> {
    IIterable::<HSTRING>::try_from(keys.iter().map(|k| HSTRING::from(*k)).collect::<Vec<_>>()).ok()
}

type Props = IMapView<HSTRING, IInspectable>;

fn value(props: &Props, key: &str) -> Option<IPropertyValue> {
    let key = HSTRING::from(key);
    if !props.HasKey(&key).ok()? {
        return None;
    }
    props.Lookup(&key).ok()?.cast::<IPropertyValue>().ok()
}

fn number(props: &Props, key: &str) -> Option<i64> {
    let v = value(props, key)?;
    Some(match v.Type().ok()? {
        PropertyType::UInt8 => v.GetUInt8().ok()? as i64,
        PropertyType::Int16 => v.GetInt16().ok()? as i64,
        PropertyType::UInt16 => v.GetUInt16().ok()? as i64,
        PropertyType::Int32 => v.GetInt32().ok()? as i64,
        PropertyType::UInt32 => v.GetUInt32().ok()? as i64,
        PropertyType::Int64 => v.GetInt64().ok()?,
        PropertyType::UInt64 => v.GetUInt64().ok()? as i64,
        PropertyType::Double => v.GetDouble().ok()? as i64,
        _ => return None,
    })
}

fn flag(props: &Props, key: &str) -> Option<bool> {
    let v = value(props, key)?;
    (v.Type().ok()? == PropertyType::Boolean)
        .then(|| v.GetBoolean().ok())
        .flatten()
}

fn string(props: &Props, key: &str) -> Option<String> {
    let v = value(props, key)?;
    match v.Type().ok()? {
        PropertyType::String => v.GetString().ok().map(|s| s.to_string()),
        PropertyType::StringArray => {
            let mut a = windows::core::Array::<HSTRING>::new();
            v.GetStringArray(&mut a).ok()?;
            Some(a.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("."))
        }
        _ => None,
    }
}

fn guid(props: &Props, key: &str) -> Option<GUID> {
    let v = value(props, key)?;
    match v.Type().ok()? {
        PropertyType::Guid => v.GetGuid().ok(),
        PropertyType::String => {
            let s = v.GetString().ok()?.to_string();
            let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            (hex.len() == 32)
                .then(|| u128::from_str_radix(&hex, 16).ok().map(GUID::from_u128))
                .flatten()
        }
        _ => None,
    }
    .filter(|g| *g != GUID::zeroed())
}

fn arrival(props: &Props) -> i64 {
    value(props, LAST_ARRIVAL)
        .filter(|v| v.Type().ok() == Some(PropertyType::DateTime))
        .and_then(|v| v.GetDateTime().ok())
        .map_or(i64::MIN, |d| d.UniversalTime)
}

fn percent(props: &Props) -> Option<i32> {
    [BATTERY_LEVEL, BATTERY_LIFE]
        .iter()
        .find_map(|k| number(props, k).filter(|v| (0..=100).contains(v)))
        .map(|v| v as i32)
}

fn present(props: &Props) -> bool {
    flag(props, PRESENT)
        .or_else(|| flag(props, DEVPKEY_PRESENT))
        .unwrap_or(false)
}

/// Drops the profile Windows appends ("Headset Hands-Free AG" -> "Headset").
pub fn display_name(name: &str) -> String {
    let text = name.trim();
    let lower = text.to_lowercase();
    for suffix in [" hands-free ag", " headset", " audio gateway", " stereo", " a2dp"] {
        if let Some(at) = lower.find(suffix)
            && at > 0
        {
            return text[..at].trim().to_string();
        }
    }
    text.to_string()
}

/// opentaskbar's `Classify`: Windows' category, the LE appearance, then the name.
pub fn classify(category: Option<&str>, appearance: Option<i64>, name: &str) -> DeviceKind {
    if let Some(category) = category {
        let segments: Vec<String> = category
            .split('.')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase())
            .collect();
        let has = |words: &[&str]| segments.iter().any(|s| words.iter().any(|w| s.contains(w)));
        if has(&["headset", "headphone", "earbud", "audio"]) {
            return DeviceKind::Headphones;
        }
        if has(&["mouse", "trackball"]) {
            return DeviceKind::Mouse;
        }
        if has(&["keyboard", "keypad"]) {
            return DeviceKind::Keyboard;
        }
        if has(&["gamepad", "gaming", "joystick"]) {
            return DeviceKind::Gamepad;
        }
        if has(&["speaker"]) {
            return DeviceKind::Speaker;
        }
        if has(&["watch", "wearable"]) {
            return DeviceKind::Watch;
        }
        if has(&["phone"]) {
            return DeviceKind::Phone;
        }
    }
    match appearance {
        Some(961) => return DeviceKind::Keyboard,
        Some(962) => return DeviceKind::Mouse,
        Some(963 | 964) => return DeviceKind::Gamepad,
        Some(192 | 193) => return DeviceKind::Watch,
        Some(64 | 65) => return DeviceKind::Phone,
        _ => {}
    }
    let text = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&["headphone", "headset", "earbud", "słuchawk"]) {
        DeviceKind::Headphones
    } else if has(&["mouse", "mysz"]) {
        DeviceKind::Mouse
    } else if has(&["keyboard", "klawiatur"]) {
        DeviceKind::Keyboard
    } else {
        DeviceKind::Generic
    }
}

struct Candidate {
    name: String,
    id: String,
    battery: i32,
    present: bool,
    arrival: i64,
    aep: Option<String>,
}

/// What one enumeration of the device nodes gives both readers.
struct Nodes {
    with_battery: HashMap<GUID, Candidate>,
    /// Present LE endpoints of containers without a battery property: (AEP id, node name).
    ble: HashMap<GUID, (String, String)>,
}

fn enumerate_nodes() -> Option<Nodes> {
    let props = names(&[
        CONTAINER,
        AEP_ID,
        BATTERY_LEVEL,
        BATTERY_LIFE,
        PRESENT,
        DEVPKEY_PRESENT,
        LAST_ARRIVAL,
    ])?;
    let nodes = wait(
        DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
            &HSTRING::new(),
            &props,
            DeviceInformationKind::Device,
        ),
        8000,
    )?;
    let mut with_battery: HashMap<GUID, Candidate> = HashMap::new();
    let mut ble: HashMap<GUID, (String, String)> = HashMap::new();
    let mut present_containers = std::collections::HashSet::new();
    for node in nodes {
        let Ok(p) = node.Properties() else { continue };
        let Some(container) = guid(&p, CONTAINER) else { continue };
        let is_present = present(&p);
        if is_present {
            present_containers.insert(container);
        }
        let name = node.Name().map(|n| n.to_string()).unwrap_or_default();
        let aep = string(&p, AEP_ID).filter(|a| !a.is_empty());
        let Some(battery) = percent(&p) else {
            if is_present
                && let Some(aep) = aep.filter(|a| a.to_lowercase().starts_with("bluetoothle#"))
                && (!ble.contains_key(&container) || !name.trim().is_empty())
            {
                ble.insert(container, (aep, name));
            }
            continue;
        };
        let id = node.Id().map(|i| i.to_string()).unwrap_or_default();
        let at = arrival(&p);
        match with_battery.get_mut(&container) {
            // A headset leaves disconnected ghost nodes with old levels: the present one, then the
            // latest arrival, wins.
            Some(existing) => {
                let prefer = if is_present != existing.present {
                    is_present
                } else {
                    at > existing.arrival
                };
                if prefer {
                    existing.name = display_name(&name);
                    existing.id = id;
                    existing.battery = battery;
                    existing.present = is_present;
                    existing.arrival = at;
                    if aep.is_some() {
                        existing.aep = aep;
                    }
                } else if existing.aep.is_none() {
                    existing.aep = aep;
                }
            }
            None => {
                with_battery.insert(
                    container,
                    Candidate {
                        name: display_name(&name),
                        id,
                        battery,
                        present: is_present,
                        arrival: at,
                        aep,
                    },
                );
            }
        }
    }
    ble.retain(|c, _| present_containers.contains(c) && !with_battery.contains_key(c));
    Some(Nodes { with_battery, ble })
}

fn pnp(nodes: &Nodes, now: f64) -> Vec<Reading> {
    let Some(props) = names(&[CONNECTED, CATEGORY, APPEARANCE]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for c in nodes.with_battery.values() {
        let Some(aep) = &c.aep else { continue };
        let Some(info) = wait(
            DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
                &HSTRING::from(aep.as_str()),
                &props,
                DeviceInformationKind::AssociationEndpoint,
            ),
            2000,
        ) else {
            continue;
        };
        let Ok(p) = info.Properties() else { continue };
        if flag(&p, CONNECTED) != Some(true) {
            continue;
        }
        let endpoint_name = info.Name().map(|n| n.to_string()).unwrap_or_default();
        let name = if endpoint_name.trim().is_empty() {
            c.name.clone()
        } else {
            endpoint_name
        };
        let kind = classify(string(&p, CATEGORY).as_deref(), number(&p, APPEARANCE), &c.name);
        out.push(Reading {
            id: info.Id().map(|i| i.to_string()).unwrap_or_else(|_| c.id.clone()),
            kind: if kind == DeviceKind::Generic {
                classify_name(&name, aep)
            } else {
                kind
            },
            name,
            level: c.battery,
            source: Source::Bluetooth,
            sampled_at: now,
            ..Reading::default()
        });
    }
    out
}

fn gatt_level(aep: &str) -> Option<(u8, String)> {
    let device = wait(BluetoothLEDevice::FromIdAsync(&HSTRING::from(aep)), 350)?;
    let read = || -> Option<u8> {
        if device.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected {
            return None;
        }
        let services = wait(
            device.GetGattServicesForUuidWithCacheModeAsync(BATTERY_SERVICE, BluetoothCacheMode::Cached),
            350,
        )?;
        if services.Status().ok()? != GattCommunicationStatus::Success {
            return None;
        }
        let list = services.Services().ok()?;
        let level = (|| {
            let service = list.GetAt(0).ok()?;
            let chars = wait(
                service.GetCharacteristicsForUuidWithCacheModeAsync(
                    BATTERY_LEVEL_CHARACTERISTIC,
                    BluetoothCacheMode::Cached,
                ),
                350,
            )?;
            if chars.Status().ok()? != GattCommunicationStatus::Success {
                return None;
            }
            let characteristic = chars.Characteristics().ok()?.GetAt(0).ok()?;
            let result = wait(
                characteristic.ReadValueWithCacheModeAsync(BluetoothCacheMode::Cached),
                350,
            )?;
            if result.Status().ok()? != GattCommunicationStatus::Success {
                return None;
            }
            let buffer = result.Value().ok()?;
            if buffer.Length().ok()? == 0 {
                return None;
            }
            DataReader::FromBuffer(&buffer).ok()?.ReadByte().ok()
        })();
        for service in list {
            let _ = service.Close();
        }
        level
    };
    let level = read();
    let name = device.Name().map(|n| n.to_string()).unwrap_or_default();
    let _ = device.Close();
    level.filter(|l| *l <= 100).map(|l| (l, name))
}

fn gatt(nodes: &Nodes, now: f64) -> Vec<Reading> {
    let mut out = Vec::new();
    for (aep, fallback) in nodes.ble.values().take(MAX_GATT_DEVICES) {
        let Some((level, name)) = gatt_level(aep) else { continue };
        let name = if name.trim().is_empty() {
            fallback.trim().to_string()
        } else {
            name.trim().to_string()
        };
        let name = if name.is_empty() {
            "Urządzenie BLE".to_string()
        } else {
            name
        };
        out.push(Reading {
            id: aep.clone(),
            kind: classify_name(&name, aep),
            name,
            level: level as i32,
            source: Source::BluetoothGatt,
            sampled_at: now,
            ..Reading::default()
        });
    }
    out
}

/// The Bluetooth devices with a battery: PnP first, then GATT for LE devices without one.
pub fn read(now: f64) -> Vec<Reading> {
    let Some(nodes) = enumerate_nodes() else {
        return Vec::new();
    };
    let mut out = pnp(&nodes, now);
    out.extend(gatt(&nodes, now));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_kinds() {
        assert_eq!(display_name("WH-1000XM4 Hands-Free AG"), "WH-1000XM4");
        assert_eq!(display_name("Headset"), "Headset");
        assert_eq!(classify(Some("Input.Mouse"), None, ""), DeviceKind::Mouse);
        assert_eq!(classify(Some("Audio.Headphone"), None, ""), DeviceKind::Headphones);
        assert_eq!(classify(None, Some(961), ""), DeviceKind::Keyboard);
        assert_eq!(classify(None, None, "Buds Pro earbuds"), DeviceKind::Headphones);
    }

    /// The Bluetooth batteries of this machine (needs a Windows session). Read-only.
    #[test]
    #[ignore]
    fn reads_bluetooth() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let start = Instant::now();
        let nodes = enumerate_nodes();
        eprintln!(
            "nodes in {} ms: {} with battery, {} BLE without",
            start.elapsed().as_millis(),
            nodes.as_ref().map_or(0, |n| n.with_battery.len()),
            nodes.as_ref().map_or(0, |n| n.ble.len())
        );
        for r in read(0.0) {
            eprintln!("{} {:?} {}% via {:?}", r.name, r.kind, r.level, r.source);
        }
        eprintln!("{} ms", start.elapsed().as_millis());
    }
}
