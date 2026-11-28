//! Quick settings the dock switches itself, as Windows 11's quick settings does: the Wi-Fi and
//! Bluetooth radios (`native::radios`), Night Light (`native::night_light`), and the Wi-Fi network
//! list with connecting and disconnecting (`native::wifi`). The system calls run on the worker
//! pool; this keeps what the tiles and the flyout show, with the change Windows is applying
//! ("Włączanie…") and the last one it refused, on the UI thread.
//!
//! The radios report their changes (StateChanged) and Night Light's record is a watched registry
//! key, so nothing polls; the network list is read when its page opens and after the network
//! changes.

use std::cell::{Cell, RefCell};

use crate::native::night_light::{read_night_light, set_night_light};
use crate::native::radios::{RadioError, RadioType, load_radios, radios_found, release_radios, set_radio};
use crate::native::shell_events::{WatchId, acquire_watch, on_watch_change};
use crate::native::status::watch_network;
use crate::native::wifi::{self, Joined, Network};
use crate::rt::{self, TimerId};
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Wifi,
    Bluetooth,
    NightLight,
}

impl Toggle {
    pub const ALL: [Toggle; 3] = [Toggle::Wifi, Toggle::Bluetooth, Toggle::NightLight];

    fn index(self) -> usize {
        self as usize
    }

    /// Its name, as quick settings labels it.
    pub fn label(self) -> &'static str {
        match self {
            Toggle::Wifi => "Wi-Fi",
            Toggle::Bluetooth => "Bluetooth",
            Toggle::NightLight => "Nocne światło",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quick {
    /// The radios are being looked up (the first time, or again because none were found).
    pub loading: bool,
    /// On, off, or None when it cannot be switched here (no radio, no Night Light record).
    pub state: [Option<bool>; 3],
    /// The state asked for while Windows applies it.
    pub pending: [Option<bool>; 3],
    /// Why the last change did not happen.
    pub error: [Option<String>; 3],
}

impl Quick {
    pub fn get(&self, t: Toggle) -> Option<bool> {
        self.state[t.index()]
    }
    pub fn pending(&self, t: Toggle) -> Option<bool> {
        self.pending[t.index()]
    }
    pub fn error(&self, t: Toggle) -> Option<&str> {
        self.error[t.index()].as_deref()
    }

    /// The line under a toggle: what it is doing, its state, and what went wrong.
    pub fn status_line(&self, t: Toggle) -> String {
        let state = match (self.pending(t), self.get(t)) {
            (Some(true), _) => "Włączanie…",
            (Some(false), _) => "Wyłączanie…",
            (None, _) if self.loading && t != Toggle::NightLight => "Wczytywanie…",
            (None, Some(true)) => "Włączone",
            (None, Some(false)) => "Wyłączone",
            (None, None) => "Niedostępne",
        };
        match self.error(t).filter(|_| self.pending(t).is_none()) {
            Some(e) => format!("{state} · {e}"),
            None => state.to_string(),
        }
    }
}

/// What the Wi-Fi list is doing.
#[derive(Clone, Debug, PartialEq)]
pub enum WifiBusy {
    Loading,
    Scanning,
    Connecting(String),
    Disconnecting(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WifiList {
    pub loaded: bool,
    pub busy: Option<WifiBusy>,
    pub has_adapter: bool,
    pub networks: Vec<Network>,
    /// The network folded open (its SSID in hex).
    pub selected: Option<String>,
    /// The last result or problem, and whether it is an error.
    pub message: Option<(String, bool)>,
    /// "Połącz automatycznie": save a new network's profile once connected.
    pub remember: bool,
}

impl Default for WifiList {
    fn default() -> Self {
        WifiList {
            loaded: false,
            busy: None,
            has_adapter: true,
            networks: Vec::new(),
            selected: None,
            message: None,
            remember: true,
        }
    }
}

impl WifiList {
    pub fn selected_network(&self) -> Option<&Network> {
        let key = self.selected.as_ref()?;
        self.networks.iter().find(|n| &n.ssid == key)
    }
}

thread_local! {
    pub static QUICK: Store<Quick> = Store::default();
    pub static WIFI: Store<WifiList> = Store::default();
    static USERS: Cell<usize> = const { Cell::new(0) };
    static HOLDS: RefCell<Vec<Unsub>> = const { RefCell::new(Vec::new()) };
    static WIFI_USERS: Cell<usize> = const { Cell::new(0) };
    static WIFI_HOLDS: RefCell<Vec<Unsub>> = const { RefCell::new(Vec::new()) };
    static SCAN_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    /// The password typed for the selected network (kept out of the stores and never logged).
    static PASSWORD: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn quick() -> Quick {
    QUICK.with(|q| q.get().clone())
}

pub fn wifi_list() -> WifiList {
    WIFI.with(|w| w.get().clone())
}

fn set_state(t: Toggle, value: Option<bool>) {
    QUICK.with(|q| q.update_if_changed(|q| q.state[t.index()] = value));
}

fn refresh_night_light() {
    set_state(Toggle::NightLight, read_night_light());
}

/// The radios' states, read on a worker; from their change events, and after a change.
fn refresh_radios() {
    rt::spawn(crate::native::radios::radio_states, |s| {
        set_state(Toggle::Wifi, s.wifi);
        set_state(Toggle::Bluetooth, s.bluetooth);
    });
}

/// Looks the radios up (asking Windows for access) and follows their changes.
fn load() {
    if QUICK.with(|q| q.get().loading) {
        return;
    }
    QUICK.with(|q| q.update(|q| q.loading = true));
    rt::spawn(
        || load_radios(|| rt::post(refresh_radios)),
        |result| {
            QUICK.with(|q| {
                q.update(|q| {
                    q.loading = false;
                    match result {
                        Ok(s) => {
                            q.state[Toggle::Wifi.index()] = s.wifi;
                            q.state[Toggle::Bluetooth.index()] = s.bluetooth;
                        }
                        Err(e) => {
                            let message = radio_message(e);
                            for t in [Toggle::Wifi, Toggle::Bluetooth] {
                                q.error[t.index()] = Some(message.into());
                            }
                        }
                    }
                })
            });
        },
    );
}

/// Keeps the toggles' states followed while held. Returns the release function.
pub fn watch_quick() -> Unsub {
    let first = USERS.with(|u| {
        u.set(u.get() + 1);
        u.get() == 1
    });
    if first {
        refresh_night_light();
        let holds = vec![
            acquire_watch(WatchId::NightLight),
            on_watch_change(&[WatchId::NightLight], refresh_night_light, 150),
        ];
        HOLDS.with(|h| *h.borrow_mut() = holds);
        load();
    }
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        let last = USERS.with(|u| {
            u.set(u.get() - 1);
            u.get() == 0
        });
        if last {
            for release in HOLDS.with(|h| std::mem::take(&mut *h.borrow_mut())) {
                release();
            }
            rt::spawn_detached(release_radios);
            QUICK.with(|q| q.set(Quick::default()));
        }
    })
}

/// A radio may still be starting (at boot): looking again when quick settings open finds it.
pub fn look_again() {
    let missing = QUICK.with(|q| {
        let q = q.get();
        q.get(Toggle::Wifi).is_none() || q.get(Toggle::Bluetooth).is_none()
    });
    if missing && USERS.with(Cell::get) > 0 {
        rt::spawn(radios_found, |found| {
            if !found || QUICK.with(|q| q.get().state[..2].iter().any(Option::is_none)) {
                load();
            }
        });
    }
}

fn radio_message(e: RadioError) -> &'static str {
    match e {
        RadioError::Denied => "Brak uprawnień",
        RadioError::Unavailable => "Niedostępne",
        RadioError::Failed => "Nie udało się zmienić",
    }
}

/// Switches a toggle: shown as "Włączanie…"/"Wyłączanie…" while Windows applies it, then its new
/// state, or the reason it did not change.
pub fn toggle(t: Toggle) {
    let q = quick();
    if q.pending(t).is_some() {
        return;
    }
    let Some(on) = q.get(t) else {
        QUICK.with(|q| q.update(|q| q.error[t.index()] = Some("Niedostępne".into())));
        return;
    };
    let target = !on;
    QUICK.with(|q| {
        q.update(|q| {
            q.pending[t.index()] = Some(target);
            q.error[t.index()] = None;
        })
    });
    rt::spawn(
        move || -> Result<(), &'static str> {
            match t {
                Toggle::Wifi => set_radio(RadioType::Wifi, target).map_err(radio_message),
                Toggle::Bluetooth => set_radio(RadioType::Bluetooth, target).map_err(radio_message),
                Toggle::NightLight => {
                    if !set_night_light(target) {
                        return Err("Niedostępne");
                    }
                    // The shell takes a moment to apply the record before it reads back.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    if read_night_light() == Some(target) {
                        Ok(())
                    } else {
                        Err("Nie udało się zmienić")
                    }
                }
            }
        },
        move |result| {
            QUICK.with(|q| {
                q.update(|q| {
                    q.pending[t.index()] = None;
                    match result {
                        Ok(()) => q.state[t.index()] = Some(target),
                        Err(e) => q.error[t.index()] = Some(e.into()),
                    }
                })
            });
            if t == Toggle::NightLight {
                refresh_night_light();
            } else {
                refresh_radios();
                if t == Toggle::Wifi && WIFI_USERS.with(Cell::get) > 0 {
                    rt::set_timeout(1500, || read_wifi(None));
                }
            }
        },
    );
}

// ---------------------------------------------------------------- the Wi-Fi list

fn set_wifi(f: impl FnOnce(&mut WifiList)) {
    WIFI.with(|w| w.update(f));
}

/// Reads the list (Windows' last scan); `message` replaces the line under the header.
fn read_wifi(message: Option<(String, bool)>) {
    rt::spawn(wifi::read_networks, move |result| {
        if WIFI_USERS.with(Cell::get) == 0 {
            return;
        }
        set_wifi(|w| {
            w.loaded = true;
            if matches!(w.busy, Some(WifiBusy::Loading | WifiBusy::Scanning)) {
                w.busy = None;
            }
            match result {
                Ok(s) => {
                    w.has_adapter = s.has_adapter;
                    w.networks = s.networks;
                    if w.selected_network().is_none() {
                        w.selected = w.networks.iter().find(|n| n.connected).map(|n| n.ssid.clone());
                    }
                    w.message = message.clone().or_else(|| {
                        if !s.has_adapter {
                            Some(("Nie znaleziono karty sieci Wi-Fi".into(), false))
                        } else if w.networks.is_empty() {
                            Some(("Nie znaleziono sieci Wi-Fi".into(), false))
                        } else {
                            None
                        }
                    });
                }
                Err(e) => {
                    w.networks.clear();
                    w.message = Some((e.0, true));
                }
            }
        });
    });
}

/// Scans, shows what Windows already knows at once, and reads again when the scan has had time.
pub fn rescan() {
    let busy = WIFI.with(|w| w.get().busy.is_some());
    if busy {
        return;
    }
    set_wifi(|w| {
        w.busy = Some(WifiBusy::Scanning);
        w.message = None;
    });
    rt::spawn(wifi::scan_networks, |result| {
        if let Err(e) = result {
            set_wifi(|w| {
                w.busy = None;
                w.message = Some((e.0, true));
            });
            return;
        }
        read_wifi(None);
        if let Some(t) = SCAN_TIMER.with(|t| t.take()) {
            rt::clear(t);
        }
        let timer = rt::set_timeout(4000, || {
            SCAN_TIMER.with(|t| t.set(None));
            if WIFI_USERS.with(Cell::get) > 0 {
                set_wifi(|w| w.busy = Some(WifiBusy::Scanning));
                read_wifi(None);
            }
        });
        SCAN_TIMER.with(|t| t.set(Some(timer)));
    });
}

/// Keeps the Wi-Fi list read (now, after a scan, and when the network changes) while held.
pub fn watch_wifi() -> Unsub {
    let first = WIFI_USERS.with(|u| {
        u.set(u.get() + 1);
        u.get() == 1
    });
    if first {
        set_wifi(|w| *w = WifiList::default());
        let holds = vec![watch_network(|| {
            let busy = WIFI.with(|w| w.get().busy.clone());
            if !matches!(busy, Some(WifiBusy::Connecting(_) | WifiBusy::Disconnecting(_))) {
                read_wifi(None);
            }
        })];
        WIFI_HOLDS.with(|h| *h.borrow_mut() = holds);
        set_wifi(|w| w.busy = Some(WifiBusy::Loading));
        read_wifi(None);
        rescan_later();
    }
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        let last = WIFI_USERS.with(|u| {
            u.set(u.get() - 1);
            u.get() == 0
        });
        if last {
            for release in WIFI_HOLDS.with(|h| std::mem::take(&mut *h.borrow_mut())) {
                release();
            }
            if let Some(t) = SCAN_TIMER.with(|t| t.take()) {
                rt::clear(t);
            }
            PASSWORD.with(|p| p.borrow_mut().clear());
            set_wifi(|w| *w = WifiList::default());
        }
    })
}

/// A fresh scan once the first read is in (the list shows what Windows knew meanwhile).
fn rescan_later() {
    rt::set_timeout(300, || {
        if WIFI_USERS.with(Cell::get) > 0 {
            WIFI.with(|w| w.update(|w| w.busy = None));
            rescan();
        }
    });
}

/// Folds a network open (or closed, when it is the open one).
pub fn select_network(ssid: &str) {
    PASSWORD.with(|p| p.borrow_mut().clear());
    set_wifi(|w| {
        if w.busy
            .as_ref()
            .is_some_and(|b| matches!(b, WifiBusy::Connecting(_) | WifiBusy::Disconnecting(_)))
        {
            return;
        }
        w.selected = if w.selected.as_deref() == Some(ssid) {
            None
        } else {
            Some(ssid.to_string())
        };
        w.message = w.selected_network().and_then(|n| {
            (!n.connected && !n.usable()).then(|| {
                (
                    if n.connectable {
                        "Połącz się z tą siecią w ustawieniach systemu Windows".to_string()
                    } else {
                        "Nie można połączyć z tą siecią".to_string()
                    },
                    false,
                )
            })
        });
    });
}

pub fn set_password(text: String) {
    PASSWORD.with(|p| *p.borrow_mut() = text);
}

pub fn set_remember(on: bool) {
    set_wifi(|w| w.remember = on);
}

/// Connects to the selected network, or disconnects it when it is the connected one.
pub fn connect_selected() {
    let w = wifi_list();
    if w.busy.is_some() {
        return;
    }
    let Some(network) = w.selected_network().cloned() else {
        return;
    };
    if network.connected {
        set_wifi(|w| {
            w.busy = Some(WifiBusy::Disconnecting(network.ssid.clone()));
            w.message = None;
        });
        let n = network.clone();
        rt::spawn(
            move || wifi::disconnect(&n),
            |result| {
                set_wifi(|w| w.busy = None);
                read_wifi(Some(match result {
                    Ok(()) => ("Rozłączono".into(), false),
                    Err(e) => (e.0, true),
                }));
            },
        );
        return;
    }
    if !network.usable() {
        return;
    }
    let password = if network.needs_password() {
        let typed = PASSWORD.with(|p| p.borrow().clone());
        if typed.is_empty() {
            set_wifi(|w| w.message = Some(("Wprowadź klucz zabezpieczeń sieci".into(), true)));
            return;
        }
        typed
    } else {
        String::new()
    };
    PASSWORD.with(|p| p.borrow_mut().clear());
    let remember = w.remember;
    set_wifi(|w| {
        w.busy = Some(WifiBusy::Connecting(network.ssid.clone()));
        w.message = None;
    });
    rt::spawn(
        move || wifi::connect(&network, &password, remember),
        |result| {
            set_wifi(|w| w.busy = None);
            read_wifi(Some(match result {
                Ok(Joined::Connected) => ("Połączono".into(), false),
                Ok(Joined::Remembered) => ("Połączono i zapisano sieć".into(), false),
                Ok(Joined::SaveFailed) => ("Połączono, ale nie udało się zapisać sieci".into(), true),
                Err(e) => (e.0, true),
            }));
        },
    );
}

/// Development captures: the toggles and the network list as a laptop would show them.
#[cfg(debug_assertions)]
pub fn set_demo(quick: Quick, list: WifiList) {
    QUICK.with(|q| q.set(quick));
    WIFI.with(|w| w.set(list));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let mut q = Quick::default();
        assert_eq!(q.status_line(Toggle::Wifi), "Niedostępne");
        q.state = [Some(true), Some(false), None];
        assert_eq!(q.status_line(Toggle::Wifi), "Włączone");
        assert_eq!(q.status_line(Toggle::Bluetooth), "Wyłączone");
        q.pending[1] = Some(true);
        assert_eq!(q.status_line(Toggle::Bluetooth), "Włączanie…");
        q.pending[1] = None;
        q.error[1] = Some("Brak uprawnień".into());
        assert_eq!(q.status_line(Toggle::Bluetooth), "Wyłączone · Brak uprawnień");
        q.loading = true;
        assert_eq!(q.status_line(Toggle::NightLight), "Niedostępne");
        q.error[0] = None;
        assert_eq!(q.status_line(Toggle::Wifi), "Wczytywanie…");
    }
}
