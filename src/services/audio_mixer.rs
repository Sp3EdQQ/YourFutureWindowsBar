//! The volume mixer, the audio devices and the player's own volume, for the sound flyout and the
//! media flyout: the default speaker's app sessions with their names and icons, the output and
//! input devices (with the switch of the default one), and the session of the app the media
//! flyout shows. The COM work runs on the worker pool (`native::audio_sessions`); this keeps what
//! the views read, on the UI thread.
//!
//! Sessions have no cheap change notification for "an app started playing", so the lists are read
//! again once a second, and only while a flyout that shows them is open (`watch_mixer`,
//! `watch_player`). Slider moves are coalesced per session: one write in flight, the latest value
//! next, so a drag never queues up stale writes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::native::app_info::file_description;
use crate::native::audio_sessions::{
    AudioDevice, PlayerSession, SessionInfo, find_player_session, list_devices, list_sessions, release_sessions,
    set_default_device, set_session_muted, set_session_volume,
};
use crate::native::status::{AudioFlow, set_endpoint_volume};
use crate::rt::{self, TimerId};
use crate::services::media::{media, program_of, source_name};
use crate::ui::store::Store;
use crate::util::Unsub;

/// One row of the mixer: an app, as Windows' volume mixer lists them. One app can hold several
/// sessions (one per process, as Discord and the browsers do); the row drives them together.
#[derive(Clone, Debug, PartialEq)]
pub struct AppVolume {
    /// The sessions' instance identifiers.
    pub ids: Vec<String>,
    /// As Windows' volume mixer names it ("Spotify", "Google Chrome", "Dźwięki systemu").
    pub name: String,
    /// What `services::icons::icon_for` takes: the exe, or the packaged app's shell:AppsFolder
    /// entry; "" for system sounds (the speaker glyph).
    pub icon: String,
    pub system: bool,
    /// One of its sessions is playing.
    pub active: bool,
    /// 0..100, of its first playing session (else its first).
    pub level: u32,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mixer {
    /// The sessions have been read once since the flyout opened.
    pub loaded: bool,
    pub apps: Vec<AppVolume>,
    /// The last change Windows refused ("Nie udało się…"), cleared by the next one that works.
    pub error: Option<String>,
}

/// The session the media flyout's slider drives.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PlayerVolume {
    /// Not looked up yet (the slider waits, disabled).
    #[default]
    Unknown,
    /// No session belongs to the player (it has not opened its audio yet).
    None,
    /// More than one session could be the player's: the slider stays disabled.
    Ambiguous,
    Found {
        id: String,
        level: u32,
        muted: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    /// The media source (GSMTC AppUserModelID) the lookup was for.
    pub app: String,
    pub volume: PlayerVolume,
    pub error: Option<String>,
}

/// The output and input devices, as the sound flyout's pickers list them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Devices {
    pub loaded: bool,
    pub outputs: Vec<AudioDevice>,
    pub inputs: Vec<AudioDevice>,
    /// The device being made the default (Windows takes a moment to move the streams).
    pub switching: Option<String>,
    pub error: Option<String>,
}

impl Devices {
    pub fn list(&self, flow: AudioFlow) -> &[AudioDevice] {
        if flow == AudioFlow::Render {
            &self.outputs
        } else {
            &self.inputs
        }
    }
}

thread_local! {
    pub static MIXER: Store<Mixer> = Store::default();
    pub static DEVICES: Store<Devices> = Store::default();
    pub static PLAYER: Store<Player> = Store::default();
    static WATCH: RefCell<Watch> = RefCell::new(Watch::default());
    static WRITES: RefCell<HashMap<String, Write>> = RefCell::new(HashMap::new());
}

#[derive(Default)]
struct Watch {
    mixer: usize,
    player: usize,
    /// Holders content with a slower look (a tile's slider): every third tick.
    player_slow: usize,
    ticks: u32,
    timer: Option<TimerId>,
    /// A read is on the workers: the next tick does not start another.
    reading: bool,
}

/// What is still to be written to one session, and whether a write is on the workers.
#[derive(Default)]
struct Write {
    level: Option<u32>,
    muted: Option<bool>,
    busy: bool,
    /// When the last write was asked for: a read older than that would put the slider back.
    at: Option<Instant>,
}

const POLL_MS: u64 = 1000;
/// A read that started before a write settled may carry the old level.
const SETTLE: Duration = Duration::from_millis(1500);

pub fn mixer() -> Mixer {
    MIXER.with(|m| m.get().clone())
}

pub fn player() -> Player {
    PLAYER.with(|p| p.get().clone())
}

/// A session's name as the mixer lists it.
fn app_name(s: &SessionInfo) -> String {
    // Windows' own name for it (AudioSrv's resource: "Dźwięki systemu").
    if s.system {
        let name = s.display_name.trim();
        return if name.is_empty() {
            "Dźwięki systemu".into()
        } else {
            name.to_string()
        };
    }
    if !s.package_app_id.is_empty() {
        let name = source_name(&s.package_app_id);
        if !name.is_empty() {
            return name;
        }
    }
    if !s.display_name.trim().is_empty() {
        return s.display_name.trim().to_string();
    }
    if !s.exe.is_empty() {
        let description = file_description(&s.exe);
        if !description.is_empty() {
            return description;
        }
        let file = s.exe.rsplit(['\\', '/']).next().unwrap_or(&s.exe);
        let stem = file
            .strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".EXE"))
            .unwrap_or(file);
        if !stem.is_empty() {
            return stem.to_string();
        }
    }
    format!("Aplikacja ({})", s.pid)
}

fn app_icon(s: &SessionInfo) -> String {
    // System sounds have no program: the flyout draws the speaker glyph for them.
    if s.system {
        return String::new();
    }
    if !s.package_app_id.is_empty() {
        return format!("shell:AppsFolder\\{}", s.package_app_id);
    }
    s.exe.clone()
}

/// The level and mute a session shows: what was last asked for while a write may still be landing.
fn settled(id: &str) -> Option<(Option<u32>, Option<bool>)> {
    WRITES.with(|w| {
        let w = w.borrow();
        let write = w.get(id)?;
        let fresh = write.busy || write.at.is_some_and(|at| at.elapsed() < SETTLE);
        fresh.then_some((write.level, write.muted))
    })
}

/// Which app a session belongs to: its package, else its program, else its process.
fn app_key(s: &SessionInfo) -> String {
    if s.system {
        "system".into()
    } else if !s.package_app_id.is_empty() {
        s.package_app_id.to_lowercase()
    } else if !s.exe.is_empty() {
        s.exe.to_lowercase()
    } else {
        format!("pid:{}", s.pid)
    }
}

/// The default device's sessions as the mixer's rows, one per app.
fn group(list: Vec<SessionInfo>) -> Vec<AppVolume> {
    let mut keys: Vec<String> = Vec::new();
    let mut apps: Vec<AppVolume> = Vec::new();
    for mut info in list.into_iter().filter(|s| s.on_default) {
        if let Some((level, muted)) = settled(&info.id) {
            info.level = level.unwrap_or(info.level);
            info.muted = muted.unwrap_or(info.muted);
        }
        let key = app_key(&info);
        match keys.iter().position(|k| *k == key) {
            Some(i) => {
                let app = &mut apps[i];
                app.ids.push(info.id);
                // The row shows the first playing session's level.
                if info.active && !app.active {
                    app.level = info.level;
                    app.muted = info.muted;
                }
                app.active |= info.active;
            }
            None => {
                keys.push(key);
                apps.push(AppVolume {
                    name: app_name(&info),
                    icon: app_icon(&info),
                    system: info.system,
                    active: info.active,
                    level: info.level,
                    muted: info.muted,
                    ids: vec![info.id],
                });
            }
        }
    }
    // Playing apps first, then by name; system sounds last, as a fixed row.
    apps.sort_by(|a, b| {
        a.system
            .cmp(&b.system)
            .then(b.active.cmp(&a.active))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    apps
}

fn apply_sessions(list: Vec<SessionInfo>) {
    let apps = group(list);
    MIXER.with(|m| {
        m.update_if_changed(|m| {
            m.loaded = true;
            m.apps = apps;
        })
    });
}

fn apply_player(app: String, found: PlayerSession) {
    // The player changed while the lookup ran: the next tick looks again.
    if media().app != app {
        return;
    }
    let volume = match found {
        PlayerSession::None => PlayerVolume::None,
        PlayerSession::Ambiguous => PlayerVolume::Ambiguous,
        PlayerSession::Found(s) => {
            let (level, muted) = settled(&s.id).unwrap_or((None, None));
            PlayerVolume::Found {
                level: level.unwrap_or(s.level),
                muted: muted.unwrap_or(s.muted),
                id: s.id,
            }
        }
    };
    PLAYER.with(|p| {
        p.update_if_changed(|p| {
            if p.app != app {
                p.error = None;
            }
            p.app = app;
            p.volume = volume;
        })
    });
}

fn wants_player() -> bool {
    WATCH.with(|w| {
        let w = w.borrow();
        w.player > 0 || w.player_slow > 0
    })
}

/// One read of what the held watches need, unless one is still on the workers.
fn read() {
    let mixer = WATCH.with(|w| w.borrow().mixer > 0);
    let player = wants_player();
    if !(mixer || player) || WATCH.with(|w| std::mem::replace(&mut w.borrow_mut().reading, true)) {
        return;
    }
    let app = if player { media().app } else { String::new() };
    let program = if app.is_empty() {
        String::new()
    } else {
        program_of(&app)
    };
    if player && app.is_empty() {
        PLAYER.with(|p| {
            p.update_if_changed(|p| {
                p.app.clear();
                p.volume = PlayerVolume::None;
            })
        });
    }
    let source = app.clone();
    rt::spawn(
        move || {
            let sessions = mixer.then(|| list_sessions(false));
            let devices = mixer.then(|| (list_devices(AudioFlow::Render), list_devices(AudioFlow::Capture)));
            let found = (!source.is_empty()).then(|| find_player_session(&source, &program));
            (sessions, devices, found)
        },
        move |(sessions, devices, found)| {
            WATCH.with(|w| w.borrow_mut().reading = false);
            if let Some(list) = sessions
                && WATCH.with(|w| w.borrow().mixer > 0)
            {
                apply_sessions(list);
            }
            if let Some((outputs, inputs)) = devices
                && WATCH.with(|w| w.borrow().mixer > 0)
            {
                DEVICES.with(|d| {
                    d.update_if_changed(|d| {
                        d.loaded = true;
                        d.outputs = outputs;
                        d.inputs = inputs;
                    })
                });
            }
            if let Some(found) = found
                && wants_player()
            {
                apply_player(app, found);
            }
        },
    );
}

/// Once a second for the flyouts; a tile's slider alone looks every third second.
fn tick() {
    let due = WATCH.with(|w| {
        let mut w = w.borrow_mut();
        w.ticks = w.ticks.wrapping_add(1);
        w.mixer > 0 || w.player > 0 || (w.player_slow > 0 && w.ticks % 3 == 0)
    });
    if due {
        read();
    }
}

fn start_timer() {
    let running = WATCH.with(|w| w.borrow().timer.is_some());
    if !running {
        let t = rt::set_interval(POLL_MS, tick);
        WATCH.with(|w| w.borrow_mut().timer = Some(t));
    }
}

fn stop_if_idle() {
    let idle = WATCH.with(|w| {
        let mut w = w.borrow_mut();
        if w.mixer > 0 || w.player > 0 || w.player_slow > 0 {
            return false;
        }
        if let Some(t) = w.timer.take() {
            rt::clear(t);
        }
        true
    });
    if idle {
        rt::spawn_detached(release_sessions);
    }
}

/// Keeps the mixer's list read (now and once a second) while held. Returns the release function.
pub fn watch_mixer() -> Unsub {
    WATCH.with(|w| w.borrow_mut().mixer += 1);
    start_timer();
    read();
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        WATCH.with(|w| w.borrow_mut().mixer -= 1);
        if WATCH.with(|w| w.borrow().mixer == 0) {
            MIXER.with(|m| m.set(Mixer::default()));
            DEVICES.with(|d| d.set(Devices::default()));
        }
        stop_if_idle();
    })
}

fn count(w: &mut Watch, slow: bool) -> &mut usize {
    if slow { &mut w.player_slow } else { &mut w.player }
}

fn hold_player(slow: bool) -> Unsub {
    WATCH.with(|w| *count(&mut w.borrow_mut(), slow) += 1);
    start_timer();
    read();
    let done = Cell::new(false);
    Box::new(move || {
        if done.replace(true) {
            return;
        }
        WATCH.with(|w| *count(&mut w.borrow_mut(), slow) -= 1);
        if !wants_player() {
            PLAYER.with(|p| p.set(Player::default()));
        }
        stop_if_idle();
    })
}

/// Keeps the media player's session looked up (now and once a second) while held.
pub fn watch_player() -> Unsub {
    hold_player(false)
}

/// The same for a slider that stays on the dock: every three seconds.
pub fn watch_player_slow() -> Unsub {
    hold_player(true)
}

/// The player's volume as the sliders show it: only for the player the media flyout shows now
/// (a lookup for the previous one is not its).
pub fn player_volume() -> PlayerVolume {
    let p = player();
    let app = media().app;
    if app.is_empty() {
        return PlayerVolume::None;
    }
    if p.app != app {
        return PlayerVolume::Unknown;
    }
    p.volume
}

/// Looks the player's session up again now (the player changed).
pub fn refresh_player() {
    if wants_player() {
        read();
    }
}

fn shown(id: &str, f: impl Fn(&mut u32, &mut bool)) {
    MIXER.with(|m| {
        m.update_if_changed(|m| {
            for app in m.apps.iter_mut().filter(|a| a.ids.iter().any(|i| i == id)) {
                f(&mut app.level, &mut app.muted);
            }
        })
    });
    PLAYER.with(|p| {
        p.update_if_changed(|p| {
            if let PlayerVolume::Found { id: pid, level, muted } = &mut p.volume
                && pid == id
            {
                f(level, muted);
            }
        })
    });
}

const FAILED: &str = "Nie udało się zmienić głośności aplikacji";

fn failed(id: &str, failed_now: bool) {
    let error = failed_now.then(|| FAILED.to_string());
    MIXER.with(|m| m.update_if_changed(|m| m.error = error.clone()));
    let player = PLAYER.with(|p| matches!(&p.get().volume, PlayerVolume::Found { id: pid, .. } if pid == id));
    if player {
        PLAYER.with(|p| p.update_if_changed(|p| p.error = error.clone()));
    }
}

/// Sends what is queued for `id`: one write on the workers at a time, the newest values next.
fn pump(id: String) {
    let job = WRITES.with(|w| {
        let mut w = w.borrow_mut();
        let write = w.get_mut(&id)?;
        if write.busy || (write.level.is_none() && write.muted.is_none()) {
            return None;
        }
        write.busy = true;
        Some((write.level.take(), write.muted.take()))
    });
    let Some((level, muted)) = job else { return };
    let target = id.clone();
    rt::spawn(
        move || {
            let mut ok = true;
            if let Some(level) = level {
                ok &= set_session_volume(&target, level);
            }
            if let Some(muted) = muted {
                ok &= set_session_muted(&target, muted);
            }
            ok
        },
        move |ok| {
            WRITES.with(|w| {
                if let Some(write) = w.borrow_mut().get_mut(&id) {
                    write.busy = false;
                    write.at = Some(Instant::now());
                }
            });
            failed(&id, !ok);
            pump(id);
        },
    );
}

fn queue(id: &str, f: impl FnOnce(&mut Write)) {
    WRITES.with(|w| {
        let mut w = w.borrow_mut();
        if w.len() > 64 {
            w.retain(|_, v| v.busy);
        }
        let write = w.entry(id.to_string()).or_default();
        f(write);
        write.at = Some(Instant::now());
    });
    pump(id.to_string());
}

/// An app's own volume (0..100), on each of its sessions. Shown at once; raising it unmutes, as
/// in Windows' mixer.
pub fn set_app_volume(ids: &[String], level: f64) {
    let level = level.clamp(0.0, 100.0).round() as u32;
    for id in ids {
        shown(id, |l, m| {
            *l = level;
            if level > 0 {
                *m = false;
            }
        });
        queue(id, |w| w.level = Some(level));
    }
}

pub fn set_app_muted(ids: &[String], muted: bool) {
    for id in ids {
        shown(id, |_, m| *m = muted);
        queue(id, |w| w.muted = Some(muted));
    }
}

/// The player's slider (only with a session found: never the master volume).
pub fn set_player_volume(level: f64) {
    if let PlayerVolume::Found { id, .. } = player().volume {
        set_app_volume(&[id], level);
    }
}

pub fn toggle_player_mute() {
    if let PlayerVolume::Found { id, muted, .. } = player().volume {
        set_app_muted(&[id], !muted);
    }
}

/// Makes `id` the default device for its flow, as picking it in Windows' quick settings does. The
/// list shows it switching until Windows answers; the endpoint notifications then move the
/// dock's speaker or microphone to it.
pub fn choose_device(id: &str) {
    let busy = DEVICES.with(|d| d.get().switching.is_some());
    if busy {
        return;
    }
    DEVICES.with(|d| {
        d.update(|d| {
            d.switching = Some(id.to_string());
            d.error = None;
        })
    });
    let target = id.to_string();
    let chosen = id.to_string();
    rt::spawn(
        move || set_default_device(&target).map_err(|e| e.code().0),
        move |result| {
            DEVICES.with(|d| {
                d.update(|d| {
                    d.switching = None;
                    match result {
                        Ok(()) => {
                            // Shown at once; the next read confirms it.
                            for list in [&mut d.outputs, &mut d.inputs] {
                                if list.iter().any(|x| x.id == chosen) {
                                    for x in list.iter_mut() {
                                        x.default = x.id == chosen;
                                    }
                                }
                            }
                        }
                        Err(code) => {
                            crate::log::write(format_args!("[audio] SetDefaultEndpoint failed: 0x{code:08x}"));
                            d.error = Some("Nie udało się przełączyć urządzenia".into());
                        }
                    }
                })
            });
            read();
        },
    );
}

/// The default microphone's volume (0..100); the endpoint's notification updates its state.
pub fn change_mic_volume(level: f64) {
    set_endpoint_volume(AudioFlow::Capture, level.clamp(0.0, 100.0).round());
}
