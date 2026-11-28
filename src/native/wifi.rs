//! Nearby Wi-Fi networks, and connecting to and disconnecting from one, as the Wi-Fi list in
//! Windows' quick settings does: through the WLAN service (WlanScan, WlanGetAvailableNetworkList,
//! WlanConnect with a saved profile or a temporary one built from the password, WlanSetProfile to
//! remember it). A port of opentaskbar's `Services/Interop/WifiNetworks.cs` (MIT).
//!
//! Everything here blocks: run it on the worker pool.

use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED, WLAN_AVAILABLE_NETWORK_HAS_PROFILE,
    WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST, WLAN_PROFILE_USER,
    WlanCloseHandle, WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanOpenHandle, WlanScan, WlanSetProfile, dot11_BSS_type_infrastructure, wlan_connection_mode_profile,
    wlan_connection_mode_temporary_profile, wlan_interface_state_connected, wlan_interface_state_disconnected,
    wlan_interface_state_disconnecting,
};
use windows::core::{GUID, PCWSTR};

use super::wide::encode_wide;

/// One network in range, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub adapter: GUID,
    /// The SSID as text (its bytes as UTF-8; hex when they are not).
    pub name: String,
    /// The SSID's bytes, in hex (how profiles name it).
    pub ssid: String,
    /// The saved profile's name; "" when Windows knows no profile for it.
    pub profile: String,
    /// Signal quality 0..100.
    pub signal: u32,
    pub secured: bool,
    pub connected: bool,
    pub connectable: bool,
    /// DOT11_AUTH_ALGORITHM and DOT11_CIPHER_ALGORITHM.
    pub auth: i32,
    pub cipher: i32,
}

impl Network {
    /// The security line under the name, as Windows writes it.
    pub fn security(&self) -> &'static str {
        match (self.auth, self.cipher) {
            (1, 0) if !self.secured => "Otwarta",
            (4, 2 | 4) => "Zabezpieczona (WPA-Personal)",
            (7, 2 | 4) => "Zabezpieczona (WPA2-Personal)",
            (9, 4) => "Zabezpieczona (WPA3-Personal)",
            _ => "Zabezpieczona",
        }
    }

    fn temporary_profile_ok(&self) -> bool {
        match (self.auth, self.cipher) {
            (1, 0) => !self.secured,
            (4 | 7, 2 | 4) | (9, 4) => true,
            _ => false,
        }
    }

    /// The dock can connect to it: with its saved profile, or with one built from a password
    /// (personal WPA/WPA2/WPA3 and open networks; enterprise ones need Windows' own dialog).
    pub fn usable(&self) -> bool {
        self.connectable && (!self.profile.is_empty() || self.temporary_profile_ok())
    }

    pub fn needs_password(&self) -> bool {
        self.secured && self.profile.is_empty() && self.usable()
    }

    /// Two reads of the same network (the list keeps the selection across reads).
    pub fn same(&self, other: &Network) -> bool {
        self.ssid == other.ssid && self.secured == other.secured && self.auth == other.auth
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub has_adapter: bool,
    pub networks: Vec<Network>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joined {
    /// Connected with the saved profile, or with a temporary one not to be remembered.
    Connected,
    /// Connected, and the network was saved for next time.
    Remembered,
    /// Connected, but Windows did not save the network.
    SaveFailed,
}

/// A WLAN failure, as a line the list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiError(pub String);

impl WifiError {
    fn code(code: u32) -> WifiError {
        WifiError(match code {
            5 => "Aby zobaczyć sieci Wi-Fi, zezwól aplikacjom klasycznym na dostęp do lokalizacji".into(),
            1062 => "Usługa Autokonfiguracja sieci WLAN nie działa".into(),
            0x8034_2002 => "Wi-Fi jest wyłączone".into(),
            _ => format!("Błąd systemu Windows {code}"),
        })
    }
}

fn check(code: u32) -> Result<(), WifiError> {
    if code == 0 { Ok(()) } else { Err(WifiError::code(code)) }
}

/// A WLAN client handle, closed when dropped.
struct Client(HANDLE);

impl Client {
    fn open() -> Result<Client, WifiError> {
        let (mut version, mut handle) = (0u32, HANDLE::default());
        check(unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) })?;
        Ok(Client(handle))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.0, None);
        }
    }
}

/// The Wi-Fi adapters, with whether each is connected, disconnecting or disconnected.
fn adapters(client: &Client) -> Result<Vec<(GUID, i32)>, WifiError> {
    unsafe {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        check(WlanEnumInterfaces(client.0, None, &mut list))?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let count = (*list).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), count);
        let out = items.iter().map(|i| (i.InterfaceGuid, i.isState.0)).collect();
        WlanFreeMemory(list as *const _);
        Ok(out)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn network_of(adapter: GUID, item: &WLAN_AVAILABLE_NETWORK) -> Option<Network> {
    let len = item.dot11Ssid.uSSIDLength as usize;
    if item.dot11BssType != dot11_BSS_type_infrastructure || len == 0 || len > 32 {
        return None;
    }
    let bytes = &item.dot11Ssid.ucSSID[..len];
    let name = match std::str::from_utf8(bytes) {
        Ok(text) => text
            .chars()
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect(),
        Err(_) => hex(bytes),
    };
    let profile = if item.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0 {
        let end = item.strProfileName.iter().position(|&c| c == 0).unwrap_or(256);
        String::from_utf16_lossy(&item.strProfileName[..end])
    } else {
        String::new()
    };
    Some(Network {
        adapter,
        name,
        ssid: hex(bytes),
        profile,
        signal: item.wlanSignalQuality,
        secured: item.bSecurityEnabled.as_bool(),
        connected: item.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
        connectable: item.bNetworkConnectable.as_bool(),
        auth: item.dot11DefaultAuthAlgorithm.0,
        cipher: item.dot11DefaultCipherAlgorithm.0,
    })
}

fn networks_of(client: &Client, adapter: GUID) -> Result<Vec<Network>, WifiError> {
    unsafe {
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        check(WlanGetAvailableNetworkList(client.0, &adapter, 0, None, &mut list))?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let count = (*list).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list).Network.as_ptr(), count);
        let out = items.iter().filter_map(|i| network_of(adapter, i)).collect();
        WlanFreeMemory(list as *const _);
        Ok(out)
    }
}

/// The connected one first, then the ones the dock can join, the strongest first; one row per
/// network (several access points of one network are listed once by Windows already, but a saved
/// profile and the plain network are not).
pub fn order(mut networks: Vec<Network>) -> Vec<Network> {
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.usable().cmp(&a.usable()))
            .then(b.signal.cmp(&a.signal))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let mut out: Vec<Network> = Vec::new();
    for n in networks {
        if !out.iter().any(|o| o.same(&n) && o.profile == n.profile) && !out.iter().any(|o| o.same(&n) && o.connected) {
            out.push(n);
        }
    }
    out
}

/// Asks every Wi-Fi adapter to scan; the results come in a few seconds later (read again then).
pub fn scan_networks() -> Result<(), WifiError> {
    let client = Client::open()?;
    let list = adapters(&client)?;
    let results: Vec<u32> = list
        .iter()
        .map(|(id, _)| unsafe { WlanScan(client.0, id, None, None, None) })
        .collect();
    match results.iter().find(|&&r| r != 0) {
        Some(&code) if results.iter().all(|&r| r != 0) => check(code),
        _ => Ok(()),
    }
}

/// The networks in range of every Wi-Fi adapter, as Windows last saw them.
pub fn read_networks() -> Result<Snapshot, WifiError> {
    let client = Client::open()?;
    let list = adapters(&client)?;
    let mut networks = Vec::new();
    let mut error = None;
    let mut read = 0;
    for (id, _) in &list {
        match networks_of(&client, *id) {
            Ok(n) => {
                networks.extend(n);
                read += 1;
            }
            Err(e) => error = Some(e),
        }
    }
    if read == 0
        && let Some(e) = error
    {
        return Err(e);
    }
    Ok(Snapshot {
        has_adapter: !list.is_empty(),
        networks: order(networks),
    })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The WLAN profile (XML) of a personal or open network, with `password` as its key: what Windows
/// saves when "Połącz automatycznie" is on.
pub fn build_profile(network: &Network, password: &str) -> Result<String, WifiError> {
    let authentication = match network.auth {
        4 => "WPAPSK",
        7 => "WPA2PSK",
        9 => "WPA3SAE",
        _ if !network.secured => "open",
        _ => {
            return Err(WifiError(
                "Ta sieć wymaga połączenia w ustawieniach systemu Windows".into(),
            ));
        }
    };
    let encryption = match network.cipher {
        0 => "none",
        2 => "TKIP",
        4 => "AES",
        _ => return Err(WifiError("Windows nie obsługuje tu szyfrowania tej sieci".into())),
    };
    let mut key = String::new();
    if network.secured {
        let raw =
            authentication != "WPA3SAE" && password.len() == 64 && password.chars().all(|c| c.is_ascii_hexdigit());
        if !raw
            && (!(8..=63).contains(&password.chars().count()) || password.chars().any(|c| !(' '..='~').contains(&c)))
        {
            return Err(WifiError("Klucz zabezpieczeń sieci musi mieć od 8 do 63 znaków".into()));
        }
        key = format!(
            "<sharedKey><keyType>{}</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            if raw { "networkKey" } else { "passPhrase" },
            escape(password)
        );
    }
    Ok(format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
         <name>{}</name><SSIDConfig><SSID><hex>{}</hex></SSID></SSIDConfig><connectionType>ESS</connectionType>\
         <connectionMode>manual</connectionMode><MSM><security><authEncryption><authentication>{authentication}\
         </authentication><encryption>{encryption}</encryption><useOneX>false</useOneX></authEncryption>{key}\
         </security></MSM></WLANProfile>",
        escape(&network.name),
        network.ssid,
    ))
}

fn connected_to(client: &Client, network: &Network) -> bool {
    networks_of(client, network.adapter).is_ok_and(|list| list.iter().any(|n| n.connected && n.same(network)))
}

fn adapter_state(client: &Client, adapter: GUID) -> Option<i32> {
    adapters(client)
        .ok()?
        .into_iter()
        .find(|(id, _)| *id == adapter)
        .map(|(_, s)| s)
}

/// Connects (with its saved profile, or one built from `password`) and waits until Windows says
/// it is connected, up to 15 s; `remember` saves a new network's profile once connected.
pub fn connect(network: &Network, password: &str, remember: bool) -> Result<Joined, WifiError> {
    let client = Client::open()?;
    let saved = !network.profile.is_empty();
    let profile = if saved {
        network.profile.clone()
    } else {
        build_profile(network, password)?
    };
    let wide = encode_wide(&profile);
    let parameters = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: if saved {
            wlan_connection_mode_profile
        } else {
            wlan_connection_mode_temporary_profile
        },
        strProfile: PCWSTR(wide.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure,
        dwFlags: 0,
    };
    check(unsafe { WlanConnect(client.0, &network.adapter, &parameters, None) })?;
    for attempt in 0..30 {
        std::thread::sleep(Duration::from_millis(500));
        let state = adapter_state(&client, network.adapter);
        if state == Some(wlan_interface_state_connected.0) && connected_to(&client, network) {
            if saved || !remember {
                return Ok(Joined::Connected);
            }
            let mut reason = 0u32;
            let stored = unsafe {
                WlanSetProfile(
                    client.0,
                    &network.adapter,
                    WLAN_PROFILE_USER,
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                    false,
                    None,
                    &mut reason,
                )
            };
            return Ok(if stored == 0 {
                Joined::Remembered
            } else {
                Joined::SaveFailed
            });
        }
        let dropped =
            state == Some(wlan_interface_state_disconnected.0) || state == Some(wlan_interface_state_disconnecting.0);
        if attempt >= 7 && dropped {
            break;
        }
    }
    Err(WifiError("Nie można połączyć z tą siecią".into()))
}

/// Disconnects and waits until Windows says so, up to 5 s.
pub fn disconnect(network: &Network) -> Result<(), WifiError> {
    let client = Client::open()?;
    if !connected_to(&client, network) {
        return Ok(());
    }
    check(unsafe { WlanDisconnect(client.0, &network.adapter, None) })?;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(250));
        if !connected_to(&client, network) {
            return Ok(());
        }
    }
    Err(WifiError("Nie można rozłączyć tej sieci".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(name: &str, auth: i32, cipher: i32, secured: bool) -> Network {
        Network {
            adapter: GUID::zeroed(),
            name: name.into(),
            ssid: hex(name.as_bytes()),
            profile: String::new(),
            signal: 70,
            secured,
            connected: false,
            connectable: true,
            auth,
            cipher,
        }
    }

    #[test]
    fn builds_profiles() {
        let home = network("Dom & <Ogród>", 7, 4, true);
        let xml = build_profile(&home, "tajne\"hasło'1").err();
        // Not ASCII: refused as Windows' own dialog would.
        assert!(xml.is_some());
        let xml = build_profile(&home, "tajne\"haslo'1").unwrap();
        assert!(xml.contains("<name>Dom &amp; &lt;Ogród&gt;</name>"));
        assert!(xml.contains(&format!("<hex>{}</hex>", hex("Dom & <Ogród>".as_bytes()))));
        assert!(xml.contains("<authentication>WPA2PSK</authentication>"));
        assert!(xml.contains("<encryption>AES</encryption>"));
        assert!(xml.contains("<keyType>passPhrase</keyType>"));
        assert!(xml.contains("<keyMaterial>tajne&quot;haslo&apos;1</keyMaterial>"));
        assert!(build_profile(&home, "krótko").is_err());
        assert!(build_profile(&home, &"a".repeat(64)).is_ok_and(|x| x.contains("networkKey")));
        assert!(build_profile(&home, &"x".repeat(64)).is_err());
        let wpa3 = network("Biuro", 9, 4, true);
        assert!(build_profile(&wpa3, "haslo1234").unwrap().contains("WPA3SAE"));
        let open = network("Kawiarnia", 1, 0, false);
        let xml = build_profile(&open, "").unwrap();
        assert!(xml.contains("<authentication>open</authentication>") && !xml.contains("sharedKey"));
        // Enterprise (WPA2-Enterprise: RSNA) is left to Windows.
        assert!(build_profile(&network("Firma", 6, 4, true), "haslo1234").is_err());
    }

    #[test]
    fn usable_and_ordered() {
        let mut saved = network("Zapisana", 6, 4, true);
        saved.profile = "Zapisana".into();
        assert!(saved.usable() && !saved.needs_password());
        let enterprise = network("Firma", 6, 4, true);
        assert!(!enterprise.usable());
        let home = network("Dom", 7, 4, true);
        assert!(home.usable() && home.needs_password());
        assert_eq!(home.security(), "Zabezpieczona (WPA2-Personal)");
        assert_eq!(network("K", 1, 0, false).security(), "Otwarta");
        let mut weak = network("Słaba", 7, 4, true);
        weak.signal = 20;
        let mut on = network("Teraz", 7, 4, true);
        on.connected = true;
        on.signal = 10;
        let names: Vec<String> = order(vec![enterprise, weak, home.clone(), on, home])
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(names, ["Teraz", "Dom", "Słaba", "Firma"]);
    }

    /// Live, read-only: what this PC's WLAN service lists.
    #[test]
    #[ignore]
    fn reads_networks_live() {
        match read_networks() {
            Ok(s) => {
                println!("adapter: {}", s.has_adapter);
                for n in s.networks {
                    println!("{} {}% {} {}", n.name, n.signal, n.security(), n.connected);
                }
            }
            Err(e) => println!("{}", e.0),
        }
    }
}
