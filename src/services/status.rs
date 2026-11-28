//! Port of `src/services/status.ts`: what the right end of the Windows taskbar shows: network,
//! volume, battery, input language. Everything follows the system's own notifications, as the
//! taskbar's icons do.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::native::shell_events::{ShellEvent, hshell, on_shell_event};
use crate::native::status::{
    AudioFlow, EndpointState, NetworkKind, keyboard_layout, read_network, set_muted, set_volume, watch_endpoint,
    watch_network,
};
use crate::native::win32::power_status;
use crate::services::windows::foreground_app;
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub network: NetworkKind,
    pub internet: bool,
    pub signal: u32,
    pub ssid: String,
    pub has_audio: bool,
    /// The default playback device's name ("Alto-falantes (Realtek(R) Audio)").
    pub audio_device: String,
    pub volume: u32,
    pub muted: bool,
    pub has_battery: bool,
    pub battery: u8,
    pub charging: bool,
    pub language: String,
    pub layout: String,
    /// The input language's full name, for the hover tip.
    pub language_name: String,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            network: NetworkKind::None,
            internet: false,
            signal: 0,
            ssid: String::new(),
            has_audio: false,
            audio_device: String::new(),
            volume: 0,
            muted: false,
            has_battery: false,
            battery: 0,
            charging: false,
            language: String::new(),
            layout: String::new(),
            language_name: String::new(),
        }
    }
}

thread_local! {
    pub static STATUS: Store<Status> = Store::default();
}

pub fn status() -> Status {
    STATUS.with(|s| s.get().clone())
}

/// Only what changed is written, so a notification that changes nothing repaints nothing.
fn assign(f: impl FnOnce(&mut Status)) {
    STATUS.with(|s| s.update_if_changed(f));
}

fn refresh_battery() {
    let p = power_status();
    assign(|s| {
        s.has_battery = p.has_battery;
        s.battery = p.percent;
        s.charging = p.charging;
    });
}

fn refresh_network() {
    let n = read_network();
    assign(|s| {
        s.network = n.kind;
        s.internet = n.internet;
        s.signal = n.signal;
        s.ssid = n.name;
    });
}

fn apply_volume(v: Option<EndpointState>) {
    assign(|s| {
        s.has_audio = v.is_some();
        s.audio_device = v.as_ref().map(|v| v.device.clone()).unwrap_or_default();
        s.volume = v.as_ref().map_or(0, |v| v.level);
        s.muted = v.as_ref().is_some_and(|v| v.muted);
    });
}

pub fn refresh_language() {
    let kb = keyboard_layout(foreground_app());
    assign(|s| {
        s.language = kb.language;
        s.layout = kb.layout;
        s.language_name = kb.name;
    });
}

/// The default speaker's volume and mute (Core Audio's notifications), the network (connectivity,
/// route and WLAN notifications) and the battery (WM_POWERBROADCAST). Returns the release function.
pub fn status_poller() -> Unsub {
    refresh_battery();
    refresh_network();
    let power = on_shell_event(|e| {
        if matches!(e, ShellEvent::Power) {
            refresh_battery();
        }
    });
    let volume = watch_endpoint(AudioFlow::Render, apply_volume);
    let network = watch_network(refresh_network);
    Box::new(move || {
        power();
        volume();
        network();
    })
}

/// Master volume (0..100) of the default device; shown at once, then confirmed by its notification.
pub fn change_volume(level: f64) {
    let next = level.clamp(0.0, 100.0).round();
    if !set_volume(next) {
        return;
    }
    assign(|s| {
        s.volume = next as u32;
        if next > 0.0 {
            s.muted = false;
        }
    });
}

/// Volume points per wheel notch, as the taskbar's speaker icon steps (2%).
pub const WHEEL_STEP: f64 = 2.0;

thread_local! {
    /// The part of a notch each wheel target has not turned into a step yet.
    static WHEEL: RefCell<HashMap<&'static str, f32>> = RefCell::new(HashMap::new());
}

/// Whole steps from wheel notches (up is positive). A precision touchpad sends fractions of a
/// notch; they add up per `target` instead of being lost.
pub fn wheel_steps(target: &'static str, notches: f32) -> i32 {
    WHEEL.with(|w| {
        let mut w = w.borrow_mut();
        let rest = w.entry(target).or_insert(0.0);
        // A turn the other way starts afresh.
        if *rest != 0.0 && rest.signum() != notches.signum() {
            *rest = 0.0;
        }
        let total = *rest + notches;
        let steps = total.trunc();
        *rest = total - steps;
        steps as i32
    })
}

/// The mouse wheel over a volume or speaker tile: 2% per notch on the default speaker.
pub fn wheel_volume(notches: f32) {
    let steps = wheel_steps("volume", notches);
    let s = status();
    if steps == 0 || !s.has_audio {
        return;
    }
    change_volume(s.volume as f64 + steps as f64 * WHEEL_STEP);
}

/// Mute toggle of the default device, as the speaker button in quick settings.
pub fn toggle_mute() {
    let muted = status().muted;
    if set_muted(!muted) {
        assign(|s| s.muted = !muted);
    }
}

/// The input language is per window: read again when the shell says it changed (HSHELL_LANGUAGE)
/// and when another window comes forward, as the taskbar's language button does.
pub fn language_poller() -> Unsub {
    refresh_language();
    on_shell_event(|e| match e {
        ShellEvent::Foreground { .. } => refresh_language(),
        ShellEvent::Shell { code, .. } if *code == hshell::LANGUAGE => refresh_language(),
        _ => {}
    })
}

#[cfg(test)]
mod tests {
    use super::wheel_steps;

    #[test]
    fn wheel_notches_add_up() {
        assert_eq!(wheel_steps("t1", 1.0), 1);
        assert_eq!(wheel_steps("t1", -2.0), -2);
        // A touchpad's fractions add up to whole steps, and the rest carries over.
        assert_eq!(wheel_steps("t2", 0.4), 0);
        assert_eq!(wheel_steps("t2", 0.4), 0);
        assert_eq!(wheel_steps("t2", 0.4), 1);
        assert_eq!(wheel_steps("t2", 0.7), 0);
        assert_eq!(wheel_steps("t2", 0.2), 1);
        // Turning back drops what was left the other way.
        assert_eq!(wheel_steps("t3", 0.9), 0);
        assert_eq!(wheel_steps("t3", -0.5), 0);
        assert_eq!(wheel_steps("t3", -0.5), -1);
        // Each target keeps its own rest.
        assert_eq!(wheel_steps("t4", 0.5), 0);
        assert_eq!(wheel_steps("t5", 0.5), 0);
        assert_eq!(wheel_steps("t4", 0.5), 1);
    }
}
