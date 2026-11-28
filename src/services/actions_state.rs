//! Port of `src/services/actions-state.ts`: the shared state of the "actions" widgets, read only
//! while one of them is placed.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::native::actions::{
    BrightnessSource, empty_recycle_bin, next_wallpaper, pictures_folder, read_brightness, read_theme, read_wallpaper,
    recycle_bin_info, set_brightness, set_light_theme, set_wallpaper, toggle_touch_keyboard,
};
use crate::native::desktop::open_uri;
use crate::native::shell_events::{SPI_SETDESKWALLPAPER, ShellEvent, on_shell_event};
use crate::native::status::{AudioFlow, EndpointState, set_endpoint_muted, watch_endpoint};
use crate::rt;
use crate::services::poller::Poller;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round, js_to_fixed};

/// What brightness answers: not read yet, nothing (no panel IOCTL, no DDC/CI), or a source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Brightness {
    #[default]
    Unknown,
    None,
    Panel,
    Ddc,
}

impl Brightness {
    fn source(self) -> Option<BrightnessSource> {
        match self {
            Brightness::Panel => Some(BrightnessSource::Panel),
            Brightness::Ddc => Some(BrightnessSource::Ddc),
            _ => None,
        }
    }
}

fn brightness_of(read: Option<(BrightnessSource, u32)>) -> (Brightness, u32) {
    match read {
        Some((BrightnessSource::Panel, l)) => (Brightness::Panel, l),
        Some((BrightnessSource::Ddc, l)) => (Brightness::Ddc, l),
        None => (Brightness::None, 0),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Actions {
    pub has_mic: bool,
    pub mic_muted: bool,
    pub mic_level: u32,
    pub mic_device: String,
    pub brightness_source: Brightness,
    pub brightness: u32,
    pub light_theme: bool,
    pub recycle_items: f64,
    pub recycle_bytes: f64,
    pub wallpaper: String,
    pub slideshow: bool,
}

thread_local! {
    pub static ACTIONS: Store<Actions> = Store::default();
}

pub fn actions() -> Actions {
    ACTIONS.with(|a| a.get().clone())
}

/// Only what changed is written, so a reading that changes nothing repaints nothing.
fn assign(f: impl FnOnce(&mut Actions)) {
    ACTIONS.with(|a| a.update_if_changed(f));
}

// ---------------------------------------------------------------- microphone

fn apply_mic(mic: Option<EndpointState>) {
    assign(|a| {
        a.has_mic = mic.is_some();
        a.mic_muted = mic.as_ref().is_some_and(|m| m.muted);
        a.mic_level = mic.as_ref().map_or(0, |m| m.level);
        a.mic_device = mic.map(|m| m.device).unwrap_or_default();
    });
}

/// The default microphone's mute, volume and device, from Core Audio's notifications.
pub fn mic_poller() -> Unsub {
    watch_endpoint(AudioFlow::Capture, apply_mic)
}

pub fn toggle_mic_mute() {
    let muted = actions().mic_muted;
    if set_endpoint_muted(AudioFlow::Capture, !muted) {
        assign(|a| a.mic_muted = !muted);
    }
}

// ---------------------------------------------------------------- brightness

thread_local! {
    static DDC_POLLER: Poller = Poller::new(60_000, false, |guard| {
        rt::spawn(read_brightness, move |b| {
            drop(guard);
            let (source, level) = brightness_of(b);
            assign(|a| {
                a.brightness_source = source;
                a.brightness = level;
            });
        });
    });
}

/// The built-in panel's brightness follows GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS (the setting
/// the quick settings slider follows): every change, keys and auto-brightness included. An
/// external monitor over DDC/CI has no change notification (its own buttons change it inside the
/// monitor), and DDC answers in tens of milliseconds over I2C: it is read again once a minute
/// (off the UI thread), the shown value follows our own sets. Returns the release function.
pub fn brightness_poller() -> Unsub {
    let live = Rc::new(Cell::new(true));
    let release_ddc: Rc<RefCell<Option<Unsub>>> = Rc::new(RefCell::new(None));
    let start_ddc = {
        let (live, release_ddc) = (live.clone(), release_ddc.clone());
        move || {
            if live.get() && release_ddc.borrow().is_none() {
                *release_ddc.borrow_mut() = Some(DDC_POLLER.with(Poller::acquire));
            }
        }
    };
    let apply = Rc::new(move |b: Option<(BrightnessSource, u32)>| {
        let (source, level) = brightness_of(b);
        assign(|a| {
            a.brightness_source = source;
            a.brightness = level;
        });
        if source == Brightness::Ddc {
            start_ddc();
        }
    });
    let first = apply.clone();
    rt::spawn(read_brightness, move |b| first(b));
    let reading = Rc::new(Cell::new(false));
    let off = on_shell_event(move |event| {
        let ShellEvent::Brightness { level } = event else {
            return;
        };
        match actions().brightness_source {
            Brightness::Panel => assign(|a| a.brightness = *level),
            Brightness::Ddc => {}
            // A panel that answered nothing before (driver loaded late): read it now.
            _ if !reading.replace(true) => {
                let (apply, reading) = (apply.clone(), reading.clone());
                rt::spawn(read_brightness, move |b| {
                    reading.set(false);
                    apply(b);
                });
            }
            _ => {}
        }
    });
    Box::new(move || {
        live.set(false);
        off();
        if let Some(release) = release_ddc.borrow_mut().take() {
            release();
        }
    })
}

/// Sets the brightness (0..100) through the source that answered, off the UI thread.
pub fn change_brightness(level: f64) {
    let Some(source) = actions().brightness_source.source() else {
        return;
    };
    let next = js_round(level.clamp(0.0, 100.0));
    rt::spawn(
        move || set_brightness(source, next),
        move |ok| {
            if ok {
                assign(|a| a.brightness = next as u32);
            }
        },
    );
}

// ---------------------------------------------------------------- theme

/// Light/dark follows WM_SETTINGCHANGE "ImmersiveColorSet", the broadcast Windows sends when it flips.
pub fn theme_poller() -> Unsub {
    let read = || {
        let (apps_light, _) = read_theme();
        assign(|a| a.light_theme = apps_light);
    };
    read();
    on_shell_event(move |event| {
        if let ShellEvent::Setting { area, .. } = event
            && area == "ImmersiveColorSet"
        {
            read();
        }
    })
}

pub fn toggle_theme() {
    let light = !actions().light_theme;
    assign(|a| a.light_theme = light);
    // Off the UI thread: the broadcast waits on every top-level window (200 ms each at most).
    rt::spawn_detached(move || {
        set_light_theme(light);
    });
}

// ---------------------------------------------------------------- touch keyboard

fn tab_tip() -> String {
    let base = std::env::var("CommonProgramW6432")
        .or_else(|_| std::env::var("CommonProgramFiles"))
        .unwrap_or_else(|_| "C:\\Program Files\\Common Files".into());
    format!("{base}\\microsoft shared\\ink\\TabTip.exe")
}

/// The taskbar's touch keyboard button; starts TabTip.exe first when its server is not running.
pub fn toggle_keyboard() {
    if toggle_touch_keyboard() {
        return;
    }
    if !open_uri(&tab_tip(), None, "open") {
        return;
    }
    // TabTip registers its COM server a moment after it starts.
    fn retry(tries: u32) {
        if toggle_touch_keyboard() || tries + 1 >= 6 {
            return;
        }
        rt::set_timeout(250, move || retry(tries + 1));
    }
    rt::set_timeout(300, || retry(0));
}

// ---------------------------------------------------------------- recycle bin

fn read_recycle_bin() {
    rt::spawn(recycle_bin_info, |info| {
        assign(|a| {
            (a.recycle_items, a.recycle_bytes) = info.unwrap_or((0.0, 0.0));
        });
    });
}

/// The Recycle Bin is read when the shell reports a change in it (SHChangeNotifyRegister on each
/// drive's $Recycle.Bin and on CSIDL_BITBUCKET) or a drive comes or goes, as Explorer's Recycle
/// Bin icon follows it. SHQueryRecycleBinW walks every item, so a burst (recycling a folder of
/// files) is read once, after it settles, and off the UI thread.
pub fn recycle_poller() -> Unsub {
    let timer: Rc<Cell<Option<rt::TimerId>>> = Rc::new(Cell::new(None));
    read_recycle_bin();
    let t = timer.clone();
    let off = on_shell_event(move |event| {
        if !matches!(event, ShellEvent::RecycleBin | ShellEvent::FreeSpace) {
            return;
        }
        rt::clear_slot(&t);
        let slot = t.clone();
        t.set(Some(rt::set_timeout(300, move || {
            slot.set(None);
            read_recycle_bin();
        })));
    });
    Box::new(move || {
        rt::clear_slot(&timer);
        off();
    })
}

/// Files dropped on the Recycle Bin go into it, with undo. Explorer's dialogs are modal: the work
/// runs on a thread of its own (an STA, as shell UI wants), and the bin is read again after.
pub fn recycle(paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        crate::native::actions::recycle_files(&paths);
        rt::post(read_recycle_bin);
    });
}

pub fn empty_recycle() {
    // After the menu closes: the confirmation dialog is modal.
    rt::set_timeout(50, || {
        empty_recycle_bin();
        read_recycle_bin();
    });
}

/// "48,3 MB": binary units as Explorer, a decimal comma below 100.
pub fn format_bytes(bytes: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let number = if value >= 100.0 || unit == 0 {
        js_round(value).to_string()
    } else {
        js_to_fixed(value, 1).replace('.', ",")
    };
    format!("{number} {}", units[unit])
}

// ---------------------------------------------------------------- wallpaper

fn read_wallpaper_now() {
    let (path, slideshow) = read_wallpaper().unwrap_or_default();
    assign(|a| {
        a.wallpaper = path;
        a.slideshow = slideshow;
    });
}

/// The wallpaper follows WM_SETTINGCHANGE SPI_SETDESKWALLPAPER, sent on every change (slideshows too).
pub fn wallpaper_poller() -> Unsub {
    read_wallpaper_now();
    on_shell_event(|event| {
        if let ShellEvent::Setting { action, .. } = event
            && *action == SPI_SETDESKWALLPAPER
        {
            read_wallpaper_now();
        }
    })
}

pub fn apply_wallpaper(path: &str) {
    if set_wallpaper(path) {
        let path = path.to_string();
        assign(|a| {
            a.wallpaper = path;
            a.slideshow = false;
        });
    }
}

pub fn advance_wallpaper() {
    if !next_wallpaper() {
        return;
    }
    rt::set_timeout(1500, || {
        if let Some((path, slideshow)) = read_wallpaper() {
            assign(|a| {
                a.wallpaper = path;
                a.slideshow = slideshow;
            });
        }
    });
}

fn is_image(name: &str) -> bool {
    let lower = name.to_lowercase();
    [".jpg", ".jpeg", ".png", ".bmp"].iter().any(|e| lower.ends_with(e))
}

fn images(dir: &str, depth: u32, limit: usize) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if found.len() >= limit {
            break;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = format!("{dir}\\{name}");
        if is_image(&name) {
            found.push(path);
        } else if depth > 0 && !name.contains('.') {
            let more = images(&path, depth - 1, limit - found.len());
            found.extend(more);
        }
    }
    found
}

#[derive(Clone, Debug, Default)]
pub struct WallpaperChoices {
    pub system: Vec<String>,
    pub user: Vec<String>,
}

thread_local! {
    static GALLERY: RefCell<Option<(Instant, WallpaperChoices)>> = const { RefCell::new(None) };
}

/// Windows' own wallpapers (%WINDIR%\Web\Wallpaper\<motyw>) and the pictures at the top of Pictures.
pub fn wallpaper_choices() -> WallpaperChoices {
    if let Some(g) = GALLERY.with(|g| {
        g.borrow()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(60))
            .map(|(_, c)| c.clone())
    }) {
        return g;
    }
    let windir = std::env::var("WINDIR")
        .or_else(|_| std::env::var("SystemRoot"))
        .unwrap_or_else(|_| "C:\\Windows".into());
    let pictures = pictures_folder();
    let choices = WallpaperChoices {
        system: images(&format!("{windir}\\Web\\Wallpaper"), 1, 16),
        user: if pictures.is_empty() {
            Vec::new()
        } else {
            images(&pictures, 0, 12)
        },
    };
    GALLERY.with(|g| *g.borrow_mut() = Some((Instant::now(), choices.clone())));
    choices
}

// The picture loader moved to services/pictures.rs; actions use it from there.
pub use crate::services::pictures::picture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_sizes() {
        assert_eq!(format_bytes(0.0), "0 B");
        assert_eq!(format_bytes(512.0), "512 B");
        assert_eq!(format_bytes(48_300_000.0), "46,1 MB");
        assert_eq!(format_bytes(150.0 * 1024.0 * 1024.0), "150 MB");
        assert!(is_image("A.JPG") && is_image("b.jpeg") && !is_image("c.gif"));
    }
}
