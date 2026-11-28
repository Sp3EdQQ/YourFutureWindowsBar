//! Port of `src/native/status.ts`: volume (Core Audio, with its change notifications), network
//! (connectivity hint, routes, WLAN) and keyboard layout, for the taskbar's status icons.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{BOOL, BOOLEAN, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::GetLocaleInfoW;
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole, eMultimedia, eRender,
};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GetBestInterface, GetIfEntry2, GetNetworkConnectivityHint, MIB_IF_ROW2, MIB_IPFORWARD_ROW2,
    MIB_NOTIFICATION_TYPE, NotifyNetworkConnectivityHintChange, NotifyRouteChange2,
};
use windows::Win32::NetworkManagement::WiFi::{
    L2_NOTIFICATION_DATA, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST, WLAN_NOTIFICATION_SOURCE_ACM,
    WLAN_NOTIFICATION_SOURCE_MSM, WLAN_NOTIFICATION_SOURCE_NONE, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
    WlanQueryInterface, WlanRegisterNotification, wlan_interface_state_connected, wlan_intf_opcode_current_connection,
};
use windows::Win32::Networking::WinSock::{AF_UNSPEC, NL_NETWORK_CONNECTIVITY_HINT};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyboardLayout, GetKeyboardLayoutList, HKL,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW, GetWindowThreadProcessId, PostMessageW};
use windows::core::{PCWSTR, implement, w};

use crate::rt::{self, TimerId};
use crate::util::Unsub;

// ---------------------------------------------------------------- audio endpoints

/// eRender (the taskbar's speaker) or eCapture (quick settings' microphone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFlow {
    Render = 0,
    Capture = 1,
}

impl AudioFlow {
    fn data_flow(self) -> EDataFlow {
        if self == AudioFlow::Render { eRender } else { eCapture }
    }
    /// The default each flow follows: the speaker the eMultimedia one, the microphone the eConsole one.
    fn role(self) -> ERole {
        if self == AudioFlow::Render {
            eMultimedia
        } else {
            eConsole
        }
    }
    fn index(self) -> usize {
        self as usize
    }
    const ALL: [AudioFlow; 2] = [AudioFlow::Render, AudioFlow::Capture];
}

#[derive(Clone, Debug, PartialEq)]
pub struct EndpointState {
    /// Master volume, 0..100.
    pub level: u32,
    pub muted: bool,
    /// The device's name as the volume tip shows it ("Alto-falantes (Realtek(R) Audio)").
    pub device: String,
}

/// A flow's default device and its IAudioEndpointVolume, with the sink its changes arrive through.
struct Binding {
    device: IMMDevice,
    volume: IAudioEndpointVolume,
    name: String,
    sink: Option<IAudioEndpointVolumeCallback>,
}

type EndpointListener = Rc<dyn Fn(Option<EndpointState>)>;

#[derive(Default)]
struct Watch {
    binding: Option<Binding>,
    state: Option<EndpointState>,
    listeners: Vec<(u64, EndpointListener)>,
    timer: Option<TimerId>,
}

thread_local! {
    static ENUMERATOR: RefCell<Option<IMMDeviceEnumerator>> = const { RefCell::new(None) };
    static WATCHES: RefCell<[Option<Watch>; 2]> = const { RefCell::new([None, None]) };
    static CLIENT: RefCell<Option<IMMNotificationClient>> = const { RefCell::new(None) };
    static NEXT_LISTENER: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Bumped on every binding: a notification of an older binding (the previous device) is dropped.
static GENERATION: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn device_enumerator() -> Option<IMMDeviceEnumerator> {
    ENUMERATOR.with(|e| {
        let mut e = e.borrow_mut();
        if e.is_none() {
            *e = unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
        }
        e.clone()
    })
}

fn friendly_name(device: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return String::new();
        };
        let store: IPropertyStore = store;
        match store.GetValue(&PKEY_Device_FriendlyName) {
            Ok(v) if v.as_raw().Anonymous.Anonymous.vt == 31 => v.to_string(),
            _ => String::new(),
        }
    }
}

fn bind(flow: AudioFlow) -> Option<Binding> {
    let devices = device_enumerator()?;
    unsafe {
        let device = devices.GetDefaultAudioEndpoint(flow.data_flow(), flow.role()).ok()?;
        let volume = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()?;
        Some(Binding {
            device,
            volume,
            name: String::new(),
            sink: None,
        })
    }
}

fn unbind(binding: Binding) {
    if let Some(sink) = &binding.sink {
        unsafe {
            let _ = binding.volume.UnregisterControlChangeNotify(sink);
        }
    }
}

fn read_state(b: &Binding) -> EndpointState {
    unsafe {
        let level = b.volume.GetMasterVolumeLevelScalar().unwrap_or(0.0);
        let muted = b.volume.GetMute().map(|m| m.as_bool()).unwrap_or(false);
        let device = if b.name.is_empty() {
            friendly_name(&b.device)
        } else {
            b.name.clone()
        };
        EndpointState {
            level: (level * 100.0).round() as u32,
            muted,
            device,
        }
    }
}

/// Runs `f` on the flow's default endpoint: the watched one, else one resolved for this call.
fn with_endpoint<T>(flow: AudioFlow, f: impl FnOnce(&Binding) -> T) -> Option<T> {
    let watched = WATCHES.with(|w| {
        w.borrow()[flow.index()].as_ref().and_then(|w| {
            w.binding
                .as_ref()
                .map(|b| (b.device.clone(), b.volume.clone(), b.name.clone()))
        })
    });
    if let Some((device, volume, name)) = watched {
        return Some(f(&Binding {
            device,
            volume,
            name,
            sink: None,
        }));
    }
    let binding = bind(flow)?;
    let out = f(&binding);
    unbind(binding);
    Some(out)
}

fn emit(flow: AudioFlow, state: Option<EndpointState>) {
    let listeners = WATCHES.with(|w| {
        let mut w = w.borrow_mut();
        let Some(watch) = w[flow.index()].as_mut() else {
            return Vec::new();
        };
        watch.state = state.clone();
        watch.listeners.iter().map(|(_, l)| l.clone()).collect::<Vec<_>>()
    });
    for l in listeners {
        l(state.clone());
    }
}

/// IAudioEndpointVolumeCallback: volume and mute changes of one binding, on Core Audio's threads.
#[implement(IAudioEndpointVolumeCallback)]
struct VolumeSink {
    flow: AudioFlow,
    generation: u64,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeSink_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        if data.is_null() {
            return Ok(());
        }
        let (level, muted) = unsafe { ((*data).fMasterVolume, (*data).bMuted.as_bool()) };
        let (flow, generation) = (self.flow, self.generation);
        rt::post(move || {
            if GENERATION[flow.index()].load(Ordering::Relaxed) != generation {
                return;
            }
            let name = WATCHES.with(|w| {
                w.borrow()[flow.index()]
                    .as_ref()
                    .and_then(|w| w.binding.as_ref().map(|b| b.name.clone()))
            });
            if let Some(device) = name {
                emit(
                    flow,
                    Some(EndpointState {
                        level: (level * 100.0).round() as u32,
                        muted,
                        device,
                    }),
                );
            }
        });
        Ok(())
    }
}

/// Binds the flow's current default device and subscribes to its volume and mute changes, as the
/// speaker icon follows them. A new sink per binding: late notifications of the previous device
/// carry an old generation and are dropped.
fn rebind(flow: AudioFlow) {
    let old = WATCHES.with(|w| w.borrow_mut()[flow.index()].as_mut().and_then(|w| w.binding.take()));
    if let Some(b) = old {
        unbind(b);
    }
    if WATCHES.with(|w| w.borrow()[flow.index()].is_none()) {
        return;
    }
    let generation = GENERATION[flow.index()].fetch_add(1, Ordering::Relaxed) + 1;
    let mut state = None;
    if let Some(mut binding) = bind(flow) {
        binding.name = friendly_name(&binding.device);
        let sink: IAudioEndpointVolumeCallback = VolumeSink { flow, generation }.into();
        if unsafe { binding.volume.RegisterControlChangeNotify(&sink) }.is_ok() {
            binding.sink = Some(sink);
        }
        state = Some(read_state(&binding));
        WATCHES.with(|w| {
            if let Some(watch) = w.borrow_mut()[flow.index()].as_mut() {
                watch.binding = Some(binding);
            }
        });
    }
    emit(flow, state);
}

/// Device events come in bursts (one per role, state and default): handled once per burst.
fn later(flow: AudioFlow, work: fn(AudioFlow)) {
    WATCHES.with(|w| {
        let mut w = w.borrow_mut();
        let Some(watch) = w[flow.index()].as_mut() else { return };
        if let Some(t) = watch.timer.take() {
            rt::clear(t);
        }
        watch.timer = Some(rt::set_timeout(50, move || {
            WATCHES.with(|w| w.borrow_mut()[flow.index()].as_mut().map(|w| w.timer = None));
            work(flow);
        }));
    });
}

fn renamed(flow: AudioFlow) {
    let device = WATCHES.with(|w| {
        w.borrow()[flow.index()]
            .as_ref()
            .and_then(|w| w.binding.as_ref().map(|b| b.device.clone()))
    });
    let Some(device) = device else { return };
    let name = friendly_name(&device);
    let (changed, state) = WATCHES.with(|w| {
        let mut w = w.borrow_mut();
        let Some(watch) = w[flow.index()].as_mut() else {
            return (false, None);
        };
        let Some(b) = watch.binding.as_mut() else {
            return (false, None);
        };
        if b.name == name {
            return (false, None);
        }
        b.name = name.clone();
        (true, watch.state.clone())
    });
    if changed && let Some(mut s) = state {
        s.device = name;
        emit(flow, Some(s));
    }
}

fn each_watched(work: fn(AudioFlow)) {
    for flow in AudioFlow::ALL {
        if WATCHES.with(|w| w.borrow()[flow.index()].is_some()) {
            later(flow, work);
        }
    }
}

/// IMMNotificationClient: a new default device or a device enabled, disabled or unplugged binds the
/// default again; a property change re-reads the bound device's name.
#[implement(IMMNotificationClient)]
struct DeviceSink;

impl IMMNotificationClient_Impl for DeviceSink_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        rt::post(|| each_watched(rebind));
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        let flow = if flow == eRender {
            AudioFlow::Render
        } else if flow == eCapture {
            AudioFlow::Capture
        } else {
            return Ok(());
        };
        if role == flow.role() {
            rt::post(move || {
                if WATCHES.with(|w| w.borrow()[flow.index()].is_some()) {
                    later(flow, rebind);
                }
            });
        }
        Ok(())
    }
    fn OnPropertyValueChanged(
        &self,
        _: &PCWSTR,
        _: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY,
    ) -> windows::core::Result<()> {
        rt::post(|| each_watched(renamed));
        Ok(())
    }
}

fn start_client() {
    let Some(devices) = device_enumerator() else { return };
    let sink: IMMNotificationClient = DeviceSink.into();
    if unsafe { devices.RegisterEndpointNotificationCallback(&sink) }.is_ok() {
        CLIENT.with(|c| *c.borrow_mut() = Some(sink));
    }
}

fn stop_client() {
    let Some(sink) = CLIENT.with(|c| c.borrow_mut().take()) else {
        return;
    };
    if let Some(devices) = device_enumerator() {
        unsafe {
            let _ = devices.UnregisterEndpointNotificationCallback(&sink);
        }
    }
}

/// Follows the flow's default endpoint: `listener` gets its state now and after every change of
/// volume, mute, name or default device (None without one). Returns the release function.
pub fn watch_endpoint(flow: AudioFlow, listener: impl Fn(Option<EndpointState>) + 'static) -> Unsub {
    let id = NEXT_LISTENER.with(|n| n.replace(n.get() + 1));
    let listener: EndpointListener = Rc::new(listener);
    let fresh = WATCHES.with(|w| {
        let mut w = w.borrow_mut();
        let fresh = w[flow.index()].is_none();
        w[flow.index()]
            .get_or_insert_with(Watch::default)
            .listeners
            .push((id, listener.clone()));
        fresh
    });
    if fresh {
        if CLIENT.with(|c| c.borrow().is_none()) {
            start_client();
        }
        rebind(flow);
    } else {
        listener(WATCHES.with(|w| w.borrow()[flow.index()].as_ref().and_then(|w| w.state.clone())));
    }
    Box::new(move || {
        let last = WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            let watch = w[flow.index()].as_mut()?;
            watch.listeners.retain(|(i, _)| *i != id);
            if !watch.listeners.is_empty() {
                return None;
            }
            w[flow.index()].take()
        });
        let Some(mut watch) = last else { return };
        if let Some(t) = watch.timer.take() {
            rt::clear(t);
        }
        GENERATION[flow.index()].fetch_add(1, Ordering::Relaxed);
        if let Some(b) = watch.binding.take() {
            unbind(b);
        }
        if WATCHES.with(|w| w.borrow().iter().all(Option::is_none)) {
            stop_client();
        }
    })
}

/// Master volume, mute and name of the flow's default device, or None without one.
pub fn read_endpoint(flow: AudioFlow) -> Option<EndpointState> {
    with_endpoint(flow, read_state)
}

/// Sets the master volume (0..100), as the quick settings slider does; unmutes like it when raised.
pub fn set_volume(level: f64) -> bool {
    set_endpoint_volume(AudioFlow::Render, level)
}

/// Sets the flow's default device volume (0..100); unmutes it when raised, as quick settings does.
pub fn set_endpoint_volume(flow: AudioFlow, level: f64) -> bool {
    let scalar = (level.clamp(0.0, 100.0) / 100.0) as f32;
    with_endpoint(flow, |b| unsafe {
        let ok = b.volume.SetMasterVolumeLevelScalar(scalar, std::ptr::null()).is_ok();
        if scalar > 0.0 {
            let _ = b.volume.SetMute(false, std::ptr::null());
        }
        ok
    })
    .unwrap_or(false)
}

/// Mutes or unmutes the flow's default device, as the speaker and microphone buttons in quick settings.
pub fn set_endpoint_muted(flow: AudioFlow, muted: bool) -> bool {
    with_endpoint(flow, |b| unsafe { b.volume.SetMute(muted, std::ptr::null()).is_ok() }).unwrap_or(false)
}

pub fn set_muted(muted: bool) -> bool {
    set_endpoint_muted(AudioFlow::Render, muted)
}

// ---------------------------------------------------------------- network

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkKind {
    Wifi,
    Ethernet,
    Other,
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetworkState {
    pub kind: NetworkKind,
    pub internet: bool,
    /// Wi-Fi signal quality 0..100 (100 when not on Wi-Fi).
    pub signal: u32,
    /// The Wi-Fi network's SSID.
    pub name: String,
}

thread_local! {
    static WLAN: RefCell<Option<Option<isize>>> = const { RefCell::new(None) };
    static NETWORK: RefCell<Option<NetworkWatch>> = const { RefCell::new(None) };
    static NETWORK_LISTENERS: RefCell<Vec<(u64, NetworkListener)>> = const { RefCell::new(Vec::new()) };
}

type NetworkListener = Rc<dyn Fn()>;

struct NetworkWatch {
    handles: Vec<HANDLE>,
    wlan: bool,
    timer: Option<TimerId>,
}

fn wlan_handle() -> Option<HANDLE> {
    WLAN.with(|w| {
        *w.borrow_mut().get_or_insert_with(|| unsafe {
            let (mut version, mut handle) = (0u32, HANDLE::default());
            (WlanOpenHandle(2, None, &mut version, &mut handle) == 0).then_some(handle.0 as isize)
        })
    })
    .map(|h| HANDLE(h as *mut c_void))
}

/// Signal quality and SSID of the connected Wi-Fi interface, from the WLAN service (the source the
/// taskbar's network icon uses).
fn read_wifi() -> (u32, String) {
    let Some(handle) = wlan_handle() else {
        return (100, String::new());
    };
    unsafe {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut list) != 0 || list.is_null() {
            return (100, String::new());
        }
        let mut out = (100, String::new());
        let count = (*list).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), count);
        for item in items {
            if item.isState != wlan_interface_state_connected {
                continue;
            }
            let mut size = 0u32;
            let mut data: *mut c_void = std::ptr::null_mut();
            if WlanQueryInterface(
                handle,
                &item.InterfaceGuid,
                wlan_intf_opcode_current_connection,
                None,
                &mut size,
                &mut data,
                None,
            ) != 0
                || data.is_null()
            {
                continue;
            }
            let attributes = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
            let ssid = &attributes.wlanAssociationAttributes.dot11Ssid;
            let len = (ssid.uSSIDLength as usize).min(32);
            out = (
                attributes.wlanAssociationAttributes.wlanSignalQuality,
                String::from_utf8_lossy(&ssid.ucSSID[..len]).into_owned(),
            );
            WlanFreeMemory(data);
            break;
        }
        WlanFreeMemory(list as *const c_void);
        out
    }
}

pub fn read_network() -> NetworkState {
    let none = NetworkState {
        kind: NetworkKind::None,
        internet: false,
        signal: 0,
        name: String::new(),
    };
    let mut internet = true;
    unsafe {
        let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
        if GetNetworkConnectivityHint(&mut hint).is_ok() {
            // 1 none, 2 local only, 3 internet, 4 constrained (captive portal)
            let level = hint.ConnectivityLevel.0;
            if level == 1 {
                return none;
            }
            internet = level == 3 || level == 0;
        }
        // The interface the route to the internet goes through; Wi-Fi is IF_TYPE_IEEE80211 (71).
        let mut index = 0u32;
        if GetBestInterface(0x0808_0808, &mut index) != 0 {
            return none;
        }
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            ..Default::default()
        };
        let kind = if GetIfEntry2(&mut row).is_ok() { row.Type } else { 0 };
        if kind == 71 {
            let watching_without_wlan = NETWORK.with(|n| n.borrow().as_ref().is_some_and(|n| !n.wlan));
            if watching_without_wlan {
                watch_wlan();
            }
            let (signal, name) = read_wifi();
            return NetworkState {
                kind: NetworkKind::Wifi,
                internet,
                signal,
                name,
            };
        }
        NetworkState {
            kind: if kind == 6 {
                NetworkKind::Ethernet
            } else {
                NetworkKind::Other
            },
            internet,
            signal: 100,
            name: String::new(),
        }
    }
}

/// From a system thread: one change report per burst, on the UI thread.
fn network_changed() {
    rt::post(|| {
        NETWORK.with(|n| {
            let mut n = n.borrow_mut();
            let Some(watch) = n.as_mut() else { return };
            if let Some(t) = watch.timer.take() {
                rt::clear(t);
            }
            watch.timer = Some(rt::set_timeout(100, || {
                NETWORK.with(|n| n.borrow_mut().as_mut().map(|w| w.timer = None));
                let listeners: Vec<Rc<dyn Fn()>> =
                    NETWORK_LISTENERS.with(|l| l.borrow().iter().map(|(_, f)| f.clone()).collect());
                for f in listeners {
                    f();
                }
            }));
        })
    });
}

unsafe extern "system" fn hint_changed(_: *const c_void, _: NL_NETWORK_CONNECTIVITY_HINT) {
    network_changed();
}

unsafe extern "system" fn route_changed(_: *const c_void, _: *const MIB_IPFORWARD_ROW2, _: MIB_NOTIFICATION_TYPE) {
    network_changed();
}

unsafe extern "system" fn wlan_changed(_: *mut L2_NOTIFICATION_DATA, _: *mut c_void) {
    network_changed();
}

fn start_network() {
    let mut handles = Vec::new();
    unsafe {
        let mut h = HANDLE::default();
        if NotifyNetworkConnectivityHintChange(Some(hint_changed), None, BOOLEAN(0), &mut h).is_ok() {
            handles.push(h);
        }
        let mut h = HANDLE::default();
        if NotifyRouteChange2(AF_UNSPEC, Some(route_changed), std::ptr::null(), BOOLEAN(0), &mut h).is_ok() {
            handles.push(h);
        }
    }
    NETWORK.with(|n| {
        *n.borrow_mut() = Some(NetworkWatch {
            handles,
            wlan: false,
            timer: None,
        })
    });
}

/// The first WlanRegisterNotification of a process waits ~400 ms on the WLAN service: it is made
/// only once the route to the internet goes through Wi-Fi (read_network), never on a wired PC.
fn watch_wlan() {
    NETWORK.with(|n| n.borrow_mut().as_mut().map(|w| w.wlan = true));
    let Some(handle) = wlan_handle() else { return };
    unsafe {
        WlanRegisterNotification(
            handle,
            WLAN_NOTIFICATION_SOURCE_ACM | WLAN_NOTIFICATION_SOURCE_MSM,
            BOOL(1),
            Some(wlan_changed),
            None,
            None,
            None,
        );
    }
}

fn stop_network() {
    let Some(watch) = NETWORK.with(|n| n.borrow_mut().take()) else {
        return;
    };
    if let Some(t) = watch.timer {
        rt::clear(t);
    }
    unsafe {
        for h in watch.handles {
            let _ = CancelMibChangeNotify2(h);
        }
        if watch.wlan
            && let Some(handle) = wlan_handle()
        {
            WlanRegisterNotification(handle, WLAN_NOTIFICATION_SOURCE_NONE, BOOL(0), None, None, None, None);
        }
    }
}

/// Calls `on_change` (once per burst) when what read_network returns may have changed, from the
/// system's notifications instead of a poll. Returns the release function.
pub fn watch_network(on_change: impl Fn() + 'static) -> Unsub {
    let id = NEXT_LISTENER.with(|n| n.replace(n.get() + 1));
    if NETWORK.with(|n| n.borrow().is_none()) {
        start_network();
    }
    NETWORK_LISTENERS.with(|l| l.borrow_mut().push((id, Rc::new(on_change))));
    Box::new(move || {
        let empty = NETWORK_LISTENERS.with(|l| {
            let mut l = l.borrow_mut();
            let before = l.len();
            l.retain(|(i, _)| *i != id);
            before != l.len() && l.is_empty()
        });
        if empty {
            stop_network();
        }
    })
}

// ---------------------------------------------------------------- keyboard layout

fn locale_info(lcid: u32, kind: u32) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetLocaleInfoW(lcid, kind, Some(&mut buf)) };
    if n > 1 {
        String::from_utf16_lossy(&buf[..(n - 1) as usize])
    } else {
        String::new()
    }
}

/// The window whose thread takes the keyboard for `hwnd`: a UWP app's frame belongs to
/// ApplicationFrameHost, while the app types into its CoreWindow, a child from its own process.
fn input_window(hwnd: Option<HWND>) -> Option<HWND> {
    let hwnd = hwnd?;
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut class) };
    if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "ApplicationFrameWindow" {
        return Some(hwnd);
    }
    let core = unsafe { FindWindowExW(hwnd, HWND::default(), w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) };
    Some(core.ok().filter(|h| !h.is_invalid()).unwrap_or(hwnd))
}

fn layouts() -> Vec<HKL> {
    let mut list = [HKL::default(); 16];
    let n = unsafe { GetKeyboardLayoutList(Some(&mut list)) };
    list[..n.max(0) as usize].to_vec()
}

/// Switches `hwnd`'s input language to the next one in the list, as Win+Space and the language
/// button do: WM_INPUTLANGCHANGEREQUEST (INPUTLANGCHANGE_FORWARD) posted to the window. A window of
/// this process gets ActivateKeyboardLayout directly. Returns the HKL asked for.
pub fn next_keyboard_layout(hwnd: Option<HWND>) -> Option<isize> {
    let hwnd = input_window(hwnd)?;
    let mut pid = 0u32;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if thread == 0 {
        return None;
    }
    let current = unsafe { GetKeyboardLayout(thread) };
    let list = layouts();
    if list.len() < 2 {
        return None;
    }
    let at = list.iter().position(|&h| h == current).map_or(0, |i| i + 1);
    let next = list[at % list.len()];
    unsafe {
        if pid == std::process::id() {
            let _ = ActivateKeyboardLayout(next, Default::default());
        } else if PostMessageW(hwnd, 0x50, WPARAM(0x2), LPARAM(next.0 as isize)).is_err() {
            return None;
        }
    }
    Some(next.0 as isize)
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct KeyboardLayout {
    /// ISO 639-2 language ("POR").
    pub language: String,
    /// The short layout name ("PTB"), numbered when the language has several layouts.
    pub layout: String,
    /// "Português (Brasil)", in the system's own language.
    pub name: String,
    pub hkl: String,
}

/// The input language of `hwnd`'s thread as the Windows tray writes it.
pub fn keyboard_layout(hwnd: Option<HWND>) -> KeyboardLayout {
    let thread = input_window(hwnd).map_or(0, |h| unsafe { GetWindowThreadProcessId(h, None) });
    let hkl = unsafe { GetKeyboardLayout(thread) }.0 as usize as u64;
    let lang = (hkl & 0xffff) as u32;
    let abbrev = locale_info(lang, 0x3).to_uppercase();
    // Base layout first (ABNT before ABNT2), so the numbers follow the ones Windows shows.
    let base = |h: u64| ((h >> 16) & 0xffff) == (h & 0xffff);
    let mut same: Vec<u64> = layouts()
        .into_iter()
        .map(|h| h.0 as usize as u64)
        .filter(|h| h & 0xffff == lang as u64)
        .collect();
    same.sort_by(|&a, &b| match (base(a), base(b)) {
        (x, y) if x == y => a.cmp(&b),
        (true, _) => std::cmp::Ordering::Less,
        _ => std::cmp::Ordering::Greater,
    });
    let index = same.iter().position(|&h| h == hkl);
    KeyboardLayout {
        language: locale_info(lang, 0x67).to_uppercase(),
        layout: match index {
            Some(i) if same.len() > 1 => format!("{abbrev}{}", i + 1),
            _ => abbrev,
        },
        name: locale_info(lang, 0x2),
        hkl: format!("{hkl:x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_layout_and_network() {
        let kb = keyboard_layout(None);
        assert!(!kb.language.is_empty());
        let _ = read_network();
    }
}
