//! Per-app audio: the Core Audio sessions of the render devices (IAudioSessionManager2,
//! IAudioSessionControl2, ISimpleAudioVolume), the endpoint lists and the default-device switch
//! through the undocumented IPolicyConfig that Windows' own sound settings use, modelled on
//! opentaskbar's `Services/Interop/CoreAudio.cs` (MIT).
//!
//! Every function here blocks on COM: call them on the worker pool (`rt::spawn`, the multithreaded
//! apartment), never on the UI thread. The session objects the mixer drives are kept between calls
//! in a process-wide cache that only the workers touch.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PWSTR, interface};

use super::status::AudioFlow;
use super::wide::encode_wide;

// ---------------------------------------------------------------- helpers

/// A string Core Audio allocated (GetId, GetDisplayName…), freed here.
fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()
}

fn data_flow(flow: AudioFlow) -> EDataFlow {
    if flow == AudioFlow::Render { eRender } else { eCapture }
}

/// The default each flow follows in the dock (the speaker eMultimedia, the microphone eConsole),
/// as `native::status` binds them.
fn role(flow: AudioFlow) -> ERole {
    if flow == AudioFlow::Render {
        eMultimedia
    } else {
        eConsole
    }
}

fn device_id(device: &IMMDevice) -> String {
    unsafe { device.GetId().map(take).unwrap_or_default() }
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

fn default_device_id(devices: &IMMDeviceEnumerator, flow: AudioFlow) -> String {
    unsafe {
        devices
            .GetDefaultAudioEndpoint(data_flow(flow), role(flow))
            .map(|d| device_id(&d))
            .unwrap_or_default()
    }
}

fn active_devices(devices: &IMMDeviceEnumerator, flow: AudioFlow) -> Vec<IMMDevice> {
    unsafe {
        let Ok(list) = devices.EnumAudioEndpoints(data_flow(flow), DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = list.GetCount().unwrap_or(0);
        (0..count).filter_map(|i| list.Item(i).ok()).collect()
    }
}

// ---------------------------------------------------------------- endpoints

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    /// The flow's default device (the one the dock's speaker or microphone follows).
    pub default: bool,
}

/// The flow's active endpoints, the default one marked, in the order Windows lists them.
pub fn list_devices(flow: AudioFlow) -> Vec<AudioDevice> {
    let Some(devices) = enumerator() else {
        return Vec::new();
    };
    let default = default_device_id(&devices, flow);
    active_devices(&devices, flow)
        .iter()
        .map(|d| {
            let id = device_id(d);
            let mut name = friendly_name(d);
            if name.is_empty() {
                name = if flow == AudioFlow::Render {
                    "Głośniki"
                } else {
                    "Mikrofon"
                }
                .into();
            }
            AudioDevice {
                default: !id.is_empty() && id.eq_ignore_ascii_case(&default),
                id,
                name,
            }
        })
        .collect()
}

/// IPolicyConfig (Windows 7 and later, not in the SDK): the interface the Sound control panel sets
/// the default endpoint through. Only set_default_endpoint is called; the methods before it are
/// declared so the vtable lines up.
#[interface("F8679F50-850A-41CF-9C72-430F290290C8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self, device: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn get_device_format(&self, device: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn reset_device_format(&self, device: PCWSTR) -> HRESULT;
    fn set_device_format(&self, device: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn get_processing_period(&self, device: PCWSTR, default: i32, period: *mut i64, minimum: *mut i64) -> HRESULT;
    fn set_processing_period(&self, device: PCWSTR, period: *mut i64) -> HRESULT;
    fn get_share_mode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn set_share_mode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn get_property_value(&self, device: PCWSTR, store: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn set_property_value(&self, device: PCWSTR, store: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn set_default_endpoint(&self, device: PCWSTR, role: ERole) -> HRESULT;
    fn set_endpoint_visibility(&self, device: PCWSTR, visible: i32) -> HRESULT;
}

/// CPolicyConfigClient.
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Makes `id` the default device for every role (console, multimedia, communications), as picking
/// it in Windows' quick settings does. The endpoint notifications then rebind the dock's speaker
/// or microphone.
pub fn set_default_device(id: &str) -> windows::core::Result<()> {
    let wide = encode_wide(id);
    unsafe {
        let policy: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
        for role in [eConsole, eMultimedia, eCommunications] {
            policy.set_default_endpoint(PCWSTR(wide.as_ptr()), role).ok()?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- sessions

/// One app's audio session on a render device, as the volume mixer lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    /// The session instance identifier: unique per session and process.
    pub id: String,
    pub pid: u32,
    /// The process image ("C:\…\Spotify.exe"); "" for system sounds or a process we may not open.
    pub exe: String,
    /// The AppUserModelID of a packaged process ("SpotifyAB.SpotifyMusic_…!Spotify"), else "".
    pub package_app_id: String,
    /// The name the app gave its session, if any ("@…" resource strings resolved).
    pub display_name: String,
    /// The "System sounds" session.
    pub system: bool,
    /// Playing now (AudioSessionStateActive), not only open.
    pub active: bool,
    /// 0..100.
    pub level: u32,
    pub muted: bool,
    /// On the default render device (the one the mixer shows).
    pub on_default: bool,
}

/// A session's volume control, kept for the mixer between calls. Core Audio's objects are
/// free-threaded and only the multithreaded workers use these, so moving them between workers is
/// sound.
struct Held(ISimpleAudioVolume);
unsafe impl Send for Held {}

static HELD: Mutex<Option<HashMap<String, Held>>> = Mutex::new(None);

fn held<R>(f: impl FnOnce(&mut HashMap<String, Held>) -> R) -> R {
    let mut guard = HELD.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Resolves "@%SystemRoot%\System32\AudioSrv.Dll,-202" style names; plain names pass through.
fn resolve_name(name: String) -> String {
    if !name.starts_with('@') {
        return name;
    }
    let source = encode_wide(&name);
    let mut out = [0u16; 260];
    unsafe {
        if windows::Win32::UI::Shell::SHLoadIndirectString(PCWSTR(source.as_ptr()), &mut out, None).is_ok() {
            let end = out.iter().position(|&c| c == 0).unwrap_or(out.len());
            return String::from_utf16_lossy(&out[..end]);
        }
    }
    String::new()
}

fn read_sessions(
    device: &IMMDevice,
    on_default: bool,
    own: u32,
    out: &mut Vec<SessionInfo>,
    keep: &mut Vec<(String, Held)>,
) {
    unsafe {
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return;
        };
        let Ok(list) = manager.GetSessionEnumerator() else {
            return;
        };
        let count = list.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(control) = list.GetSession(i) else { continue };
            let (Ok(control2), Ok(volume)) = (
                control.cast::<IAudioSessionControl2>(),
                control.cast::<ISimpleAudioVolume>(),
            ) else {
                continue;
            };
            let Ok(state) = control2.GetState() else { continue };
            if state == AudioSessionStateExpired {
                continue;
            }
            let pid = control2.GetProcessId().unwrap_or(0);
            if pid == own {
                continue;
            }
            let id = control2.GetSessionInstanceIdentifier().map(take).unwrap_or_default();
            let id = if id.is_empty() { format!("pid:{pid}:{i}") } else { id };
            if out.iter().any(|s| s.id == id) {
                continue;
            }
            let system = control2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK;
            let (Ok(level), Ok(muted)) = (volume.GetMasterVolume(), volume.GetMute()) else {
                continue;
            };
            let (exe, package_app_id) = if system || pid == 0 {
                (String::new(), String::new())
            } else {
                (super::win32::exe_path_of(pid), super::win32::packaged_app_id(pid))
            };
            out.push(SessionInfo {
                id: id.clone(),
                pid,
                exe,
                package_app_id,
                display_name: resolve_name(control2.GetDisplayName().map(take).unwrap_or_default()),
                system,
                active: state == AudioSessionStateActive,
                level: (level.clamp(0.0, 1.0) * 100.0).round() as u32,
                muted: muted.as_bool(),
                on_default,
            });
            keep.push((id, Held(volume)));
        }
    }
}

/// The sessions of the default render device, or with `all` of every active one (the default
/// device's first). The volume controls are kept for `set_session_*`.
pub fn list_sessions(all: bool) -> Vec<SessionInfo> {
    let Some(devices) = enumerator() else {
        return Vec::new();
    };
    let own = std::process::id();
    let default = default_device_id(&devices, AudioFlow::Render);
    let mut out = Vec::new();
    let mut keep = Vec::new();
    let mut render = active_devices(&devices, AudioFlow::Render);
    render.sort_by_key(|d| !device_id(d).eq_ignore_ascii_case(&default));
    for device in &render {
        let on_default = device_id(device).eq_ignore_ascii_case(&default);
        if !all && !on_default {
            continue;
        }
        read_sessions(device, on_default, own, &mut out, &mut keep);
    }
    held(|h| {
        // Sessions seen now replace the kept ones; the rest stay until `release_sessions`, so a
        // device-only listing does not drop the player's session on another device.
        for (id, v) in keep {
            h.insert(id, v);
        }
        if h.len() > 256 {
            h.clear();
        }
    });
    out
}

/// Runs `f` on a kept session's volume control, listing the sessions again if it is not kept.
fn with_session(id: &str, f: impl Fn(&ISimpleAudioVolume) -> bool) -> bool {
    let run = |f: &dyn Fn(&ISimpleAudioVolume) -> bool| held(|h| h.get(id).map(|v| f(&v.0)));
    if let Some(ok) = run(&f) {
        if ok {
            return true;
        }
        // A session that went away fails: forget it, and look again.
        held(|h| h.remove(id));
    }
    list_sessions(true);
    run(&f).unwrap_or(false)
}

/// The app's own volume (0..100), as the mixer's slider; raising it unmutes, as Windows does.
pub fn set_session_volume(id: &str, level: u32) -> bool {
    let scalar = level.min(100) as f32 / 100.0;
    with_session(id, |v| unsafe {
        let ok = v.SetMasterVolume(scalar, std::ptr::null()).is_ok();
        if ok && scalar > 0.0 && v.GetMute().is_ok_and(|m| m.as_bool()) {
            let _ = v.SetMute(false, std::ptr::null());
        }
        ok
    })
}

pub fn set_session_muted(id: &str, muted: bool) -> bool {
    with_session(id, |v| unsafe { v.SetMute(muted, std::ptr::null()).is_ok() })
}

/// Drops the kept session controls (the mixer and the players' sliders are gone).
pub fn release_sessions() {
    let old = HELD.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(old);
}

// ---------------------------------------------------------------- the player's session

/// What the media flyout's slider controls: the playing app's own session, or nothing when no
/// session, or more than one equally likely, belongs to it.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerSession {
    None,
    Ambiguous,
    Found(SessionInfo),
}

/// The AppUserModelIDs the process's visible top-level windows carry (desktop apps such as Firefox
/// publish their media ID there).
fn window_app_ids(pid: u32) -> Vec<String> {
    struct Find {
        pid: u32,
        hwnds: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let find = unsafe { &mut *(lp.0 as *mut Find) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == find.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            find.hwnds.push(hwnd);
        }
        BOOL(1)
    }
    let mut find = Find { pid, hwnds: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut find as *mut Find as isize));
    }
    let mut ids: Vec<String> = find
        .hwnds
        .into_iter()
        .take(16)
        .map(super::app_info::window_app_id)
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// "C:\x\Spotify.exe" → "Spotify"; "chrome" → "chrome".
fn stem(value: &str) -> &str {
    let name = value.trim();
    let name = &name[name.rfind(['\\', '/']).map_or(0, |i| i + 1)..];
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// How surely a session belongs to the media source `source` (GSMTC's SourceAppUserModelId):
/// 2 for the same AppUserModelID (the packaged process's, or one of its windows'), 1 for the same
/// program (the source's resolved program path `program`, the exe name, or a Chromium app or
/// profile ID built on the browser's), 0 for no match. A port of opentaskbar's
/// AppAudioSessionMatcher, plus the program path the shell resolves the ID to.
pub fn match_rank(exe: &str, package_app_id: &str, window_ids: &[String], source: &str, program: &str) -> u8 {
    let source = source.trim();
    if source.is_empty() {
        return 0;
    }
    if package_app_id.eq_ignore_ascii_case(source) || window_ids.iter().any(|w| w.eq_ignore_ascii_case(source)) {
        return 2;
    }
    let app = stem(exe);
    if app.is_empty() {
        return 0;
    }
    if !program.is_empty() && program.eq_ignore_ascii_case(exe) {
        return 1;
    }
    if let Some(bang) = source.find('!') {
        let application = &source[bang + 1..];
        return u8::from(
            package_app_id.is_empty()
                && !application.eq_ignore_ascii_case("App")
                && app.eq_ignore_ascii_case(application),
        );
    }
    let src = stem(source);
    if src.eq_ignore_ascii_case(app) {
        return 1;
    }
    // Chromium app and profile IDs append dot-separated parts to the browser's ID.
    let browser = app.eq_ignore_ascii_case("chrome") || app.eq_ignore_ascii_case("msedge");
    u8::from(
        browser
            && src.len() > app.len()
            && src.as_bytes()[app.len()] == b'.'
            && src[..app.len()].eq_ignore_ascii_case(app),
    )
}

/// Picks the one session that best matches (`ranks[i]` for `sessions[i]`): the higher rank wins,
/// then a playing session over an idle one. Two equally good candidates are ambiguous: an app ID
/// alone cannot tell such streams apart, so the slider is disabled rather than guessing.
pub fn select(sessions: &[SessionInfo], ranks: &[u8]) -> PlayerSession {
    let mut best: Option<usize> = None;
    let mut best_score = 0u8;
    let mut tied = false;
    for (i, s) in sessions.iter().enumerate() {
        let rank = ranks.get(i).copied().unwrap_or(0);
        if rank == 0 || s.pid == 0 || s.system {
            continue;
        }
        let score = rank * 2 + u8::from(s.active);
        if score > best_score {
            best = Some(i);
            best_score = score;
            tied = false;
        } else if score == best_score {
            tied = true;
        }
    }
    match best {
        None => PlayerSession::None,
        Some(_) if tied => PlayerSession::Ambiguous,
        Some(i) => PlayerSession::Found(sessions[i].clone()),
    }
}

/// The session of the media source `source` (`program`: the program path the shell resolves it
/// to, "" if none), on any active render device.
pub fn find_player_session(source: &str, program: &str) -> PlayerSession {
    if source.trim().is_empty() {
        return PlayerSession::None;
    }
    let sessions = list_sessions(true);
    let mut windows: HashMap<u32, Vec<String>> = HashMap::new();
    let ranks: Vec<u8> = sessions
        .iter()
        .map(|s| {
            if s.system || s.pid == 0 {
                return 0;
            }
            let direct = match_rank(&s.exe, &s.package_app_id, &[], source, program);
            if direct == 2 || !s.package_app_id.is_empty() {
                return direct;
            }
            // Desktop apps can publish an opaque media ID as a window property (Firefox).
            let ids = windows.entry(s.pid).or_insert_with(|| window_app_ids(s.pid));
            match_rank(&s.exe, &s.package_app_id, ids, source, program)
        })
        .collect();
    select(&sessions, &ranks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, exe: &str, active: bool) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            pid: 10,
            exe: exe.into(),
            package_app_id: String::new(),
            display_name: String::new(),
            system: false,
            active,
            level: 50,
            muted: false,
            on_default: true,
        }
    }

    #[test]
    fn ranks_sources() {
        let none: &[String] = &[];
        assert_eq!(match_rank(r"C:\x\Spotify.exe", "", none, "Spotify.exe", ""), 1);
        assert_eq!(match_rank(r"C:\x\chrome.exe", "", none, "Chrome", ""), 1);
        assert_eq!(match_rank(r"C:\x\msedge.exe", "", none, "MSEdge", ""), 1);
        assert_eq!(
            match_rank(r"C:\x\chrome.exe", "", none, "Chrome.UserData.Default", ""),
            1
        );
        assert_eq!(match_rank(r"C:\x\chromium.exe", "", none, "Chrome", ""), 0);
        assert_eq!(match_rank(r"C:\x\firefox.exe", "", none, "308046B0AF4A39CB", ""), 0);
        let firefox = ["308046B0AF4A39CB".to_string()];
        assert_eq!(match_rank(r"C:\x\firefox.exe", "", &firefox, "308046B0AF4A39CB", ""), 2);
        assert_eq!(
            match_rank(r"C:\x\firefox.exe", "", none, "308046B0AF4A39CB", r"c:\x\FIREFOX.EXE"),
            1
        );
        let music = "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic";
        assert_eq!(
            match_rank(r"C:\p\Microsoft.Media.Player.exe", music, none, music, ""),
            2
        );
        // An unpackaged process named like the source's application part.
        assert_eq!(match_rank(r"C:\x\Foo.exe", "", none, "Vendor.Foo_abc!Foo", ""), 1);
        // "App" says nothing about the process.
        assert_eq!(match_rank(r"C:\x\App.exe", "", none, "Vendor.Foo_abc!App", ""), 0);
        // A packaged process with another ID is someone else.
        assert_eq!(
            match_rank(r"C:\x\Foo.exe", "Other_x!Foo", none, "Vendor.Foo_abc!Foo", ""),
            0
        );
        assert_eq!(match_rank(r"C:\x\Spotify.exe", "", none, "", ""), 0);
    }

    #[test]
    fn selects_one_or_none() {
        let a = session("a", r"C:\x\Spotify.exe", false);
        let b = session("b", r"C:\x\Spotify.exe", true);
        // The playing one wins over the idle one.
        assert_eq!(
            select(&[a.clone(), b.clone()], &[1, 1]),
            PlayerSession::Found(b.clone())
        );
        // Two equally likely: ambiguous, never a guess.
        assert_eq!(select(&[a.clone(), a.clone()], &[1, 1]), PlayerSession::Ambiguous);
        // A stronger match wins over a weaker playing one.
        assert_eq!(
            select(&[a.clone(), b.clone()], &[2, 1]),
            PlayerSession::Found(a.clone())
        );
        assert_eq!(select(std::slice::from_ref(&a), &[0]), PlayerSession::None);
        assert_eq!(select(&[], &[]), PlayerSession::None);
        // A tie below the best does not matter.
        let c = session("c", r"C:\x\Spotify.exe", false);
        assert_eq!(select(&[b.clone(), a, c], &[1, 1, 1]), PlayerSession::Found(b));
    }

    #[test]
    fn stems() {
        assert_eq!(stem(r"C:\a\b\Spotify.EXE"), "Spotify");
        assert_eq!(stem("chrome"), "chrome");
        assert_eq!(stem(".exe"), ".exe");
    }

    fn mta() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
    }

    /// Live, and changes nothing: makes the device that already is the console default the console
    /// default again through IPolicyConfig, which proves the vtable (a wrong slot would land on
    /// another method). `cargo test policy_config_live -- --ignored`.
    #[test]
    #[ignore]
    fn policy_config_live() {
        mta();
        let devices = enumerator().expect("enumerator");
        let id = unsafe { devices.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map(|d| device_id(&d))
            .expect("a default speaker");
        let wide = encode_wide(&id);
        unsafe {
            let policy: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL).expect("policy");
            policy
                .set_default_endpoint(PCWSTR(wide.as_ptr()), eConsole)
                .ok()
                .expect("set");
        }
        let after = unsafe { devices.GetDefaultAudioEndpoint(eRender, eConsole) }.map(|d| device_id(&d));
        assert_eq!(after.ok(), Some(id.clone()));
        assert!(
            list_devices(AudioFlow::Render)
                .iter()
                .any(|d| d.id == id && d.name.len() > 1)
        );
    }

    /// Live, read-only: which session each media source (GSMTC) gets.
    #[test]
    #[ignore]
    fn player_match_live() {
        mta();
        for m in crate::native::media::read_sessions() {
            let found = find_player_session(&m.app_id, "");
            let found = match found {
                PlayerSession::Found(s) => format!("found {} ({})", s.exe, s.pid),
                other => format!("{other:?}"),
            };
            println!("{:?} playing={} -> {found}", m.app_id, m.playing);
        }
    }

    /// Live, and changes nothing: writes each session's own level back to it.
    #[test]
    #[ignore]
    fn session_volume_live() {
        mta();
        let sessions = list_sessions(true);
        println!("{} sessions", sessions.len());
        for s in &sessions {
            println!("{:>3}% {} {} {:?} {}", s.level, s.pid, s.exe, s.display_name, s.active);
            assert!(set_session_volume(&s.id, s.level), "{}", s.id);
        }
        release_sessions();
    }
}
