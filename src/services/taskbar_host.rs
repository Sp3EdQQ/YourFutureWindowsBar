//! Port of `src/services/taskbar-host.ts`: the dock as the session's taskbar host (see
//! native/tray_host.rs): notification-area icons, and the overlay badges, progress and thumbnail
//! toolbars apps set with ITaskbarList3, all forwarded on to Explorer. Runs only while a widget
//! uses it. Pictures stay in memory (the original wrote them to PNG files for its renderer).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::native::registry::{read_user_dword, read_user_string, user_subkeys, write_user_dword};
use crate::native::shell_events::{ShellEvent, WatchId, on_shell_event, on_watch_change, watch_destroyed};
use crate::native::shell_icon::Rgba;
use crate::native::shell_item::known_folder_path;
use crate::native::tray_host::{
    HostEvent, IconButton, IconTarget, NIF_SHOWTIP, NotifyIconMessage, TBL_SET_OVERLAY_ICON, TaskbandMessage,
    ThumbBarCall, broadcast_taskbar_button_created, broadcast_taskbar_created, click_icon, popup_icon, start_tray_host,
    stop_tray_host, window_alive,
};
use crate::native::win32::{
    Rect, cursor_pos, exe_path_of, from_key, list_taskbar_windows, mouse_hover_time, window_pid,
};
use crate::rt::{self, TimerId};
use crate::ui::image::Pixels;
use crate::ui::store::Store;
use crate::util::Unsub;

/// A picture from an app (icon, badge, toolbar button), shared by everything that shows it; equal
/// when it is the same picture.
#[derive(Clone, Debug)]
pub struct Img(pub Rc<Pixels>);

impl PartialEq for Img {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrayIcon {
    pub key: String,
    pub hwnd: isize,
    pub uid: u32,
    pub guid: String,
    pub callback: u32,
    pub version: u32,
    pub tip: String,
    pub image: Option<Img>,
    pub hidden: bool,
    pub exe: String,
    /// Windows 11 shows it on the taskbar (Settings > Personalization > Taskbar > Other icons).
    pub promoted: bool,
    /// NIF_SHOWTIP came with the icon: a version-4 icon then gets the standard tooltip (tip);
    /// without it Explorer shows no tooltip and sends NIN_POPUPOPEN / NIN_POPUPCLOSE.
    pub show_tip: bool,
}

impl TrayIcon {
    fn target(&self) -> IconTarget {
        IconTarget {
            hwnd: self.hwnd,
            uid: self.uid,
            callback: self.callback,
            version: self.version,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OverlayBadge {
    /// Lower-cased exe path of the window that set it: the key app icons use.
    pub key: String,
    pub image: Img,
}

/// ITaskbarList3 progress on a taskbar button.
#[derive(Clone, Debug, PartialEq)]
pub struct ButtonProgress {
    pub key: String,
    /// TBPF_*: 1 indeterminate, 2 normal, 4 error, 8 paused.
    pub state: u32,
    /// 0..1
    pub value: f64,
}

/// A thumbnail toolbar button (ITaskbarList3::ThumbBarAddButtons).
#[derive(Clone, Debug, PartialEq)]
pub struct ThumbButton {
    pub id: u32,
    /// hIcon (THB_ICON), or None to use the image list's picture at `bitmap`.
    pub icon: Option<Img>,
    pub bitmap: u32,
    pub tip: String,
    /// THBF_*: 1 disabled, 2 dismiss on click, 4 no background, 8 hidden, 0x10 non-interactive.
    pub flags: u32,
}

/// What an app set for its window's thumbnail: toolbar, image list, tooltip, clip (client coordinates).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThumbBar {
    pub buttons: Vec<ThumbButton>,
    pub images: Vec<Option<Img>>,
    pub tooltip: String,
    pub clip: Option<Rect>,
}

/// The picture a thumbnail button shows: its own icon, else its image list entry.
pub fn thumb_button_image(bar: &ThumbBar, button: &ThumbButton) -> Option<Img> {
    button
        .icon
        .clone()
        .or_else(|| bar.images.get(button.bitmap as usize).cloned().flatten())
}

thread_local! {
    pub static TRAY: Store<Vec<TrayIcon>> = Store::default();
    /// Overlay badges by window handle.
    pub static OVERLAYS: Store<HashMap<isize, OverlayBadge>> = Store::default();
    /// Progress (downloads, copies, installs) by window handle.
    pub static PROGRESS: Store<HashMap<isize, ButtonProgress>> = Store::default();
    /// Thumbnail toolbars, tooltips and clips by window handle.
    pub static THUMB_BARS: Store<HashMap<isize, ThumbBar>> = Store::default();
    static IMAGES: RefCell<HashMap<(u64, u32), Rc<Pixels>>> = RefCell::new(HashMap::new());
    static SETTINGS: RefCell<Vec<IconSetting>> = const { RefCell::new(Vec::new()) };
    static QUICK_SETTINGS_IDS: RefCell<HashSet<(isize, u32)>> = RefCell::new(HashSet::new());
    static USERS: Cell<usize> = const { Cell::new(0) };
    static OFF: RefCell<Vec<Unsub>> = const { RefCell::new(Vec::new()) };
    static PRUNE_TIMER: Cell<Option<TimerId>> = const { Cell::new(None) };
    static POPUP: RefCell<Popup> = RefCell::new(Popup::default());
}

pub fn tray_icons() -> Vec<TrayIcon> {
    TRAY.with(|t| t.get().clone())
}

/// The progress an app shows on its button (the first of its windows that has one).
pub fn progress_for(exe: &str) -> Option<ButtonProgress> {
    let key = exe.to_lowercase();
    PROGRESS.with(|p| p.get().values().find(|p| p.key == key).cloned())
}

/// Thumbnail toolbar of a window, if its app set one.
pub fn thumb_bar(hwnd: isize) -> Option<ThumbBar> {
    THUMB_BARS.with(|t| t.get().get(&hwnd).cloned())
}

/// One picture per distinct set of pixels: the same icon sent again is the same image.
fn icon_image(px: Option<Rgba>) -> Option<Img> {
    let px = px?;
    let key = (crate::runtime::proc::hash(&px.rgba), px.width);
    let rc = IMAGES.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 512 {
            m.clear();
        }
        m.entry(key)
            .or_insert_with(|| Rc::new(Pixels::new(px.width, px.height, px.rgba)))
            .clone()
    });
    Some(Img(rc))
}

// ---------------------------------------------------------------- promoted icons (registry)

const NOTIFY_ICON_SETTINGS: &str = "Control Panel\\NotifyIconSettings";

/// One subkey of HKCU\Control Panel\NotifyIconSettings: Explorer's record of one tray icon, named
/// by IconGuid when the icon has a GUID, else by ExecutablePath + UID. IsPromoted 1 = on the taskbar.
#[derive(Clone, Debug)]
struct IconSetting {
    sub: String,
    /// Lower-case, no braces, or "".
    guid: String,
    /// Full lower-cased path, known-folder prefix resolved.
    exe: String,
    uid: u32,
    promoted: bool,
}

fn read_promoted() {
    let mut next = Vec::new();
    for sub in user_subkeys(NOTIFY_ICON_SETTINGS) {
        let full = format!("{NOTIFY_ICON_SETTINGS}\\{sub}");
        let mut path = read_user_string(&full, "ExecutablePath").unwrap_or_default();
        // Paths are stored like the shell's default AppUserModelIDs: a known-folder GUID prefix.
        if path.starts_with('{')
            && let Some(end) = path.find('}')
        {
            let base = known_folder_path(&path[..=end]);
            if !base.is_empty() {
                path = format!("{base}{}", &path[end + 1..]);
            }
        }
        next.push(IconSetting {
            guid: read_user_string(&full, "IconGuid")
                .unwrap_or_default()
                .replace(['{', '}'], "")
                .to_lowercase(),
            exe: path.to_lowercase(),
            uid: read_user_dword(&full, "UID").unwrap_or(0),
            promoted: read_user_dword(&full, "IsPromoted") == Some(1),
            sub,
        });
    }
    SETTINGS.with(|s| *s.borrow_mut() = next);
}

/// Explorer's record for an icon: by IconGuid when it has one, else by ExecutablePath + UID.
fn setting_of(guid: &str, exe: &str, uid: u32) -> Option<IconSetting> {
    let guid = guid.replace(['{', '}'], "").to_lowercase();
    SETTINGS.with(|s| {
        let s = s.borrow();
        if !guid.is_empty()
            && let Some(hit) = s.iter().find(|x| x.guid == guid)
        {
            return Some(hit.clone());
        }
        if exe.is_empty() {
            return None;
        }
        let exe = exe.to_lowercase();
        s.iter()
            .find(|x| x.guid.is_empty() && x.exe == exe && x.uid == uid)
            .cloned()
    })
}

fn is_promoted(guid: &str, exe: &str, uid: u32) -> bool {
    setting_of(guid, exe, uid).is_some_and(|s| s.promoted)
}

/// Moves an icon between the taskbar and the hidden-icons flyout the way Windows 11 does: IsPromoted
/// in the icon's NotifyIconSettings subkey. The key's change notification (apply_promoted) moves
/// the icon. One Explorer has no record of cannot be moved (false).
pub fn set_tray_icon_promoted(icon: &TrayIcon, promote: bool) -> bool {
    let Some(setting) = setting_of(&icon.guid, &icon.exe, icon.uid) else {
        let who = if icon.guid.is_empty() {
            format!("{}#{}", icon.exe, icon.uid)
        } else {
            icon.guid.clone()
        };
        crate::log::write(format_args!("[tray] no NotifyIconSettings entry for {who}"));
        return false;
    };
    if setting.promoted == promote {
        return true;
    }
    write_user_dword(
        &format!("{NOTIFY_ICON_SETTINGS}\\{}", setting.sub),
        "IsPromoted",
        promote as u32,
    )
}

// ---------------------------------------------------------------- messages from the host

const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;

/// Explorer's own volume (7820AE73), network (7820AE74) and power (7820AE75) icons: Windows 11
/// shows that state on the Quick Settings button, never in the tray; the dock's system button too.
fn quick_settings_icon(guid: &str) -> bool {
    let g = guid.to_lowercase();
    ["73", "74", "75"]
        .iter()
        .any(|n| g == format!("7820ae{n}-23e3-4229-82c1-e41cb67d5b9c"))
}

fn on_notify_icon(m: NotifyIconMessage) {
    // Later calls may name the icon by hwnd and uid alone: remember the pair.
    if !m.guid.is_empty() && quick_settings_icon(&m.guid) {
        QUICK_SETTINGS_IDS.with(|q| q.borrow_mut().insert((m.hwnd, m.uid)));
    }
    if QUICK_SETTINGS_IDS.with(|q| q.borrow().contains(&(m.hwnd, m.uid))) {
        return;
    }
    let key = if m.flags & NIF_GUID != 0 && !m.guid.is_empty() {
        m.guid.clone()
    } else {
        format!("{}:{}", m.hwnd, m.uid)
    };
    let icons = tray_icons();
    let index = icons
        .iter()
        .position(|i| i.key == key || (!m.guid.is_empty() && i.guid == m.guid) || (i.hwnd == m.hwnd && i.uid == m.uid));
    if m.message == 2 {
        // NIM_DELETE
        if let Some(i) = index {
            TRAY.with(|t| t.update(|t| drop(t.remove(i))));
        }
        return;
    }
    if !matches!(m.message, 0 | 1 | 4) {
        return;
    }
    let prev = index.map(|i| icons[i].clone());
    if prev.is_none() && m.message == 4 {
        return;
    }
    let exe = match &prev {
        Some(p) if !p.exe.is_empty() => p.exe.clone(),
        _ => exe_path_of(window_pid(from_key(m.hwnd))),
    };
    let guid = if m.guid.is_empty() {
        prev.as_ref().map(|p| p.guid.clone()).unwrap_or_default()
    } else {
        m.guid.clone()
    };
    let next = TrayIcon {
        key,
        hwnd: if m.hwnd != 0 {
            m.hwnd
        } else {
            prev.as_ref().map_or(0, |p| p.hwnd)
        },
        uid: m.uid,
        callback: if m.flags & NIF_MESSAGE != 0 {
            m.callback
        } else {
            prev.as_ref().map_or(0, |p| p.callback)
        },
        version: if m.message == 4 {
            m.version
        } else {
            prev.as_ref().map_or(0, |p| p.version)
        },
        tip: if m.flags & NIF_TIP != 0 {
            m.tip.clone()
        } else {
            prev.as_ref().map(|p| p.tip.clone()).unwrap_or_default()
        },
        image: if m.flags & NIF_ICON != 0 {
            icon_image(m.icon).or_else(|| prev.as_ref().and_then(|p| p.image.clone()))
        } else {
            prev.as_ref().and_then(|p| p.image.clone())
        },
        hidden: if m.flags & NIF_STATE != 0 && m.state_mask & NIS_HIDDEN != 0 {
            m.state & NIS_HIDDEN != 0
        } else {
            prev.as_ref().is_some_and(|p| p.hidden)
        },
        promoted: is_promoted(&guid, &exe, m.uid),
        // A behaviour flag, not a "member valid" bit: the add says it, and a modify that sets the
        // tip says it again (apps pass their whole uFlags); other modifies keep what the icon had.
        show_tip: if m.message == 0 || m.flags & NIF_TIP != 0 {
            m.flags & NIF_SHOWTIP != 0
        } else {
            prev.as_ref().is_some_and(|p| p.show_tip)
        },
        exe,
        guid,
    };
    if prev.as_ref() == Some(&next) {
        return;
    }
    TRAY.with(|t| {
        t.update(|t| match index {
            Some(i) => t[i] = next,
            None => t.push(next),
        })
    });
}

// SetProgressValue: WM_USER + 0x40, lParam the value scaled to 0..65535.
// SetProgressState: WM_USER + 0x41, lParam the TBPF_* flags (0 clears).
const TBL_SET_PROGRESS_VALUE: u32 = 0x440;
const TBL_SET_PROGRESS_STATE: u32 = 0x441;

fn exe_key(hwnd: isize) -> String {
    exe_path_of(window_pid(from_key(hwnd))).to_lowercase()
}

fn on_progress(hwnd: isize, msg: u32, lparam: isize) {
    let prev = PROGRESS.with(|p| p.get().get(&hwnd).cloned());
    if msg == TBL_SET_PROGRESS_STATE {
        if lparam == 0 {
            if prev.is_some() {
                PROGRESS.with(|p| p.update(|p| drop(p.remove(&hwnd))));
            }
            return;
        }
        let state = lparam as u32;
        if prev.as_ref().is_some_and(|p| p.state == state) {
            return;
        }
        let key = prev.as_ref().map_or_else(|| exe_key(hwnd), |p| p.key.clone());
        let value = prev.as_ref().map_or(0.0, |p| p.value);
        PROGRESS.with(|p| p.update(|p| drop(p.insert(hwnd, ButtonProgress { key, state, value }))));
        return;
    }
    let value = (lparam as f64 / 65535.0).clamp(0.0, 1.0);
    if prev.as_ref().is_some_and(|p| (p.value - value).abs() < 0.005) {
        return;
    }
    // A value with no progress shown switches the button to normal progress, as Explorer does.
    let state = match &prev {
        None => 2,
        Some(p) if p.state == 1 => 2,
        Some(p) => p.state,
    };
    let key = prev.as_ref().map_or_else(|| exe_key(hwnd), |p| p.key.clone());
    PROGRESS.with(|p| p.update(|p| drop(p.insert(hwnd, ButtonProgress { key, state, value }))));
}

fn on_thumb_bar(hwnd: isize, call: ThumbBarCall) {
    let had = THUMB_BARS.with(|t| t.get().get(&hwnd).cloned());
    let prev = had.clone().unwrap_or_default();
    let mut next = prev.clone();
    match call {
        ThumbBarCall::Images(images) => next.images = images.into_iter().map(icon_image).collect(),
        ThumbBarCall::Tooltip(text) => next.tooltip = text.unwrap_or_default(),
        ThumbBarCall::Clip(rect) => next.clip = rect,
        // Explorer takes the toolbar once per window; a second add replaces it here.
        ThumbBarCall::Add(buttons) => {
            next.buttons = buttons
                .into_iter()
                .map(|b| ThumbButton {
                    id: b.id,
                    icon: if b.mask & 0x2 != 0 { icon_image(b.icon) } else { None },
                    bitmap: if b.mask & 0x1 != 0 { b.bitmap } else { 0 },
                    tip: if b.mask & 0x4 != 0 { b.tip } else { String::new() },
                    flags: if b.mask & 0x8 != 0 { b.flags } else { 0 },
                })
                .collect();
        }
        ThumbBarCall::Update(buttons) => {
            next.buttons = prev
                .buttons
                .iter()
                .map(|old| match buttons.iter().find(|u| u.id == old.id) {
                    None => old.clone(),
                    Some(b) => ThumbButton {
                        id: old.id,
                        icon: if b.mask & 0x2 != 0 {
                            icon_image(b.icon.clone())
                        } else {
                            old.icon.clone()
                        },
                        bitmap: if b.mask & 0x1 != 0 { b.bitmap } else { old.bitmap },
                        tip: if b.mask & 0x4 != 0 {
                            b.tip.clone()
                        } else {
                            old.tip.clone()
                        },
                        flags: if b.mask & 0x8 != 0 { b.flags } else { old.flags },
                    },
                })
                .collect();
        }
    }
    if had.is_some() && prev == next {
        return;
    }
    THUMB_BARS.with(|t| t.update(|t| drop(t.insert(hwnd, next))));
}

fn on_taskband(m: TaskbandMessage) {
    let hwnd = m.wparam as isize;
    if let Some(call) = m.thumb_bar {
        on_thumb_bar(hwnd, call);
        return;
    }
    if m.msg == TBL_SET_PROGRESS_VALUE || m.msg == TBL_SET_PROGRESS_STATE {
        on_progress(hwnd, m.msg, m.lparam);
        return;
    }
    if m.msg != TBL_SET_OVERLAY_ICON {
        return;
    }
    if m.lparam == 0 {
        if OVERLAYS.with(|o| o.get().contains_key(&hwnd)) {
            OVERLAYS.with(|o| o.update(|o| drop(o.remove(&hwnd))));
        }
        return;
    }
    let Some(image) = icon_image(m.icon) else { return };
    let badge = OverlayBadge {
        key: exe_key(hwnd),
        image,
    };
    OVERLAYS.with(|o| o.update_if_changed(|o| drop(o.insert(hwnd, badge))));
}

// ---------------------------------------------------------------- lifetime

/// Drops icons, badges and progress whose window is gone (an app that quit without NIM_DELETE).
fn prune() {
    TRAY.with(|t| t.update_if_changed(|t| t.retain(|i| window_alive(i.hwnd))));
    OVERLAYS.with(|o| o.update_if_changed(|o| o.retain(|h, _| window_alive(*h))));
    PROGRESS.with(|p| p.update_if_changed(|p| p.retain(|h, _| window_alive(*h))));
    THUMB_BARS.with(|t| t.update_if_changed(|t| t.retain(|h, _| window_alive(*h))));
}

/// "Mostrar na barra de tarefas" changed in Settings: the registry key's change notification.
fn apply_promoted() {
    read_promoted();
    TRAY.with(|t| {
        t.update_if_changed(|t| {
            for i in t.iter_mut() {
                i.promoted = is_promoted(&i.guid, &i.exe, i.uid);
            }
        })
    });
}

/// The windows behind icons, badges and progress: shell-events reports their destruction.
fn sync_watched() {
    let mut hwnds: Vec<isize> = TRAY.with(|t| t.get().iter().map(|i| i.hwnd).collect());
    hwnds.extend(OVERLAYS.with(|o| o.get().keys().copied().collect::<Vec<_>>()));
    hwnds.extend(PROGRESS.with(|p| p.get().keys().copied().collect::<Vec<_>>()));
    hwnds.extend(THUMB_BARS.with(|t| t.get().keys().copied().collect::<Vec<_>>()));
    watch_destroyed(hwnds);
}

/// A watched window was destroyed: drop what it owned, hidden tray windows included.
fn drop_window(hwnd: isize) {
    TRAY.with(|t| t.update_if_changed(|t| t.retain(|i| i.hwnd != hwnd)));
    OVERLAYS.with(|o| o.update_if_changed(|o| drop(o.remove(&hwnd))));
    PROGRESS.with(|p| p.update_if_changed(|p| drop(p.remove(&hwnd))));
    THUMB_BARS.with(|t| t.update_if_changed(|t| drop(t.remove(&hwnd))));
}

fn start() {
    read_promoted();
    start_tray_host(|event| {
        match event {
            HostEvent::NotifyIcon(m) => on_notify_icon(m),
            HostEvent::Taskband(m) => on_taskband(m),
        }
        sync_watched();
    });
    // Apps (re)apply overlay badges when told their taskbar button exists.
    rt::set_timeout(500, || {
        let hwnds: Vec<isize> = list_taskbar_windows(false).into_iter().map(|w| w.hwnd).collect();
        broadcast_taskbar_button_created(&hwnds);
    });
    // Settings come from their registry key's change notification. Dead icons are dropped when
    // their window is destroyed (shell-events' destroy hook on the owners' threads); after an
    // Explorer restart every icon is checked once.
    let events = on_shell_event(|e| match e {
        ShellEvent::Destroyed { hwnd } => drop_window(*hwnd),
        ShellEvent::ExplorerRestarted => {
            if let Some(t) = PRUNE_TIMER.with(Cell::take) {
                rt::clear(t);
            }
            PRUNE_TIMER.with(|p| {
                p.set(Some(rt::set_timeout(150, || {
                    PRUNE_TIMER.with(|p| p.set(None));
                    prune();
                    sync_watched();
                })))
            });
        }
        _ => {}
    });
    OFF.with(|o| {
        o.borrow_mut().extend([
            Box::new(|| watch_destroyed(Vec::new())) as Unsub,
            on_watch_change(&[WatchId::NotifyIcons], apply_promoted, 150),
            events,
        ])
    });
}

/// Starts hosting the tray and task band; returns the release function.
pub fn acquire_taskbar_host() -> Unsub {
    if USERS.with(|u| u.replace(u.get() + 1)) == 0 {
        start();
    }
    let released = Cell::new(false);
    Box::new(move || {
        if released.replace(true) {
            return;
        }
        if USERS.with(|u| {
            u.set(u.get() - 1);
            u.get()
        }) != 0
        {
            return;
        }
        for off in OFF.with(|o| std::mem::take(&mut *o.borrow_mut())) {
            off();
        }
        if let Some(t) = PRUNE_TIMER.with(Cell::take) {
            rt::clear(t);
        }
        end_tray_popup();
        stop_tray_host();
        TRAY.with(|t| t.set(Vec::new()));
        OVERLAYS.with(|o| o.set(HashMap::new()));
        PROGRESS.with(|p| p.set(HashMap::new()));
        THUMB_BARS.with(|t| t.set(HashMap::new()));
    })
}

/// Plays a click on a tray icon to the app that owns it, anchored at the pointer.
pub fn click_tray_icon(icon: &TrayIcon, button: IconButton) {
    // A press puts the app's hover popup away first, as the pointer leaving would.
    end_tray_popup();
    click_icon(icon.target(), button, cursor_pos());
}

/// Whether an icon's owner draws its own hover popup (v4 without NIF_SHOWTIP) instead of the
/// standard tooltip.
pub fn owns_popup(icon: &TrayIcon) -> bool {
    icon.version >= 4 && !icon.show_tip && icon.callback != 0
}

#[derive(Default)]
struct Popup {
    /// The icon whose app was told NIN_POPUPOPEN.
    shown: Option<TrayIcon>,
    timer: Option<TimerId>,
    /// The icon whose hover is not yet stable.
    pending: String,
    /// The icon under the pointer, and the short grace before a leave counts.
    hover: String,
    leave: Option<TimerId>,
}

/// The pointer entered or left a tray icon (on the bar or in the flyout). For an icon that draws
/// its own popup, Explorer waits for the system hover time and sends NIN_POPUPOPEN, then
/// NIN_POPUPCLOSE when the pointer leaves; the same here. Other icons: nothing (their standard
/// tooltip is the hover tip's job).
pub fn hover_tray_icon(icon: &TrayIcon, hovered: bool) {
    if !owns_popup(icon) {
        return;
    }
    let key = icon.key.clone();
    if !hovered {
        let leave = POPUP.with(|p| {
            let mut p = p.borrow_mut();
            if p.hover != key {
                return false;
            }
            p.hover.clear();
            if let Some(t) = p.leave.take() {
                rt::clear(t);
            }
            true
        });
        if !leave {
            return;
        }
        // The icon and its hit reach both report hover: moving between them is not leaving.
        let timer = rt::set_timeout(50, move || {
            let (still, pending, shown) = POPUP.with(|p| {
                let mut p = p.borrow_mut();
                p.leave = None;
                (
                    p.hover == key,
                    p.pending == key,
                    p.shown.as_ref().is_some_and(|s| s.key == key),
                )
            });
            if still {
                return;
            }
            if pending {
                POPUP.with(|p| {
                    let mut p = p.borrow_mut();
                    if let Some(t) = p.timer.take() {
                        rt::clear(t);
                    }
                    p.pending.clear();
                });
            }
            if shown {
                end_tray_popup();
            }
        });
        POPUP.with(|p| p.borrow_mut().leave = Some(timer));
        return;
    }
    let busy = POPUP.with(|p| {
        let mut p = p.borrow_mut();
        p.hover = key.clone();
        if let Some(t) = p.leave.take() {
            rt::clear(t);
        }
        p.shown.as_ref().is_some_and(|s| s.key == key) || p.pending == key
    });
    if busy {
        return;
    }
    end_tray_popup();
    let target = icon.clone();
    let timer = rt::set_timeout(mouse_hover_time() as u64, move || {
        POPUP.with(|p| {
            let mut p = p.borrow_mut();
            p.timer = None;
            p.pending.clear();
            p.shown = Some(target.clone());
        });
        popup_icon(target.target(), true, cursor_pos());
    });
    POPUP.with(|p| {
        let mut p = p.borrow_mut();
        p.pending = key;
        p.timer = Some(timer);
    });
}

/// Closes the open hover popup (pointer gone, click, drag), if any.
pub fn end_tray_popup() {
    let shown = POPUP.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(t) = p.timer.take() {
            rt::clear(t);
        }
        p.pending.clear();
        p.shown.take()
    });
    if let Some(icon) = shown {
        popup_icon(icon.target(), false, cursor_pos());
    }
}

/// Re-asks every app for its icons (after Explorer restarts, or to recover a lost one).
pub fn refresh_tray() {
    broadcast_taskbar_created();
}
