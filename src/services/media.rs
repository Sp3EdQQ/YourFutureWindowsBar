//! Port of `src/services/media.ts`: the media sessions Windows knows (native/media.rs), the one the
//! dock shows, its transport controls, and its position played between the session's own updates.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::native::media::{MediaAction, MediaSession, control, on_sessions_change, read_sessions, stop_watching};
use crate::native::shell_icon::Rgba;
use crate::native::shell_item::{PKEY_DISPLAY_NAME, item_strings, program_of_app_id};
use crate::rt;
use crate::services::clock::{ClockSubscription, now_ms, on_clock};
use crate::services::icons::icon_for;
use crate::services::poller::{dock_covered, on_dock_covered_change};
use crate::services::taskbar_host::Img;
use crate::services::windows::{RunningApp, desktop, focus_window, launch};
use crate::ui::image::Pixels;
use crate::ui::store::Store;
use crate::util::Unsub;

/// One app's media session, as the Windows media flyout pages through them.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSource {
    pub app_id: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// The session Windows routes media keys to.
    pub current: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub active: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub app: String,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    /// When position was sampled (ms), to extrapolate progress between updates.
    pub sampled_at: f64,
    /// The session's thumbnail.
    pub art: Option<Img>,
    /// Every app with a media session, in the order Windows lists them.
    pub sources: Vec<MediaSource>,
}

thread_local! {
    pub static MEDIA: Store<Media> = Store::default();
    /// Ticks when the position played reaches its next whole second (see sync_clock).
    pub static MEDIA_CLOCK: Store<u64> = Store::default();
    static USERS: Cell<usize> = const { Cell::new(0) };
    /// A session the user picked (menu, flyout); followed until it goes away.
    static CHOSEN: RefCell<String> = const { RefCell::new(String::new()) };
    /// The last list read, applied again when the user picks another session.
    static LAST: RefCell<Vec<MediaSession>> = const { RefCell::new(Vec::new()) };
    static READING: Cell<bool> = const { Cell::new(false) };
    static DIRTY: Cell<bool> = const { Cell::new(false) };
    static CLOCK: RefCell<Option<ClockSubscription>> = const { RefCell::new(None) };
    /// The picture made from the last artwork, so the same artwork is not converted again.
    static ART: RefCell<Option<(Arc<Rgba>, Img)>> = const { RefCell::new(None) };
    static COVERED_HOOK: Cell<bool> = const { Cell::new(false) };
    static NAMES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

pub fn media() -> Media {
    MEDIA.with(|m| m.get().clone())
}

/// The session to show: the one picked, else the one media keys reach, else one playing, else the first.
fn pick(sessions: &[MediaSession]) -> Option<&MediaSession> {
    let chosen = CHOSEN.with(|c| c.borrow().clone());
    (!chosen.is_empty())
        .then(|| sessions.iter().find(|s| s.app_id == chosen))
        .flatten()
        .or_else(|| sessions.iter().find(|s| s.current))
        .or_else(|| sessions.iter().find(|s| s.playing))
        .or_else(|| sessions.first())
}

fn art_of(artwork: &Option<Arc<Rgba>>) -> Option<Img> {
    let a = artwork.as_ref()?;
    if let Some(img) = ART.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|(k, _)| Arc::ptr_eq(k, a))
            .map(|(_, i)| i.clone())
    }) {
        return Some(img);
    }
    let img = Img(Rc::new(Pixels::new(a.width, a.height, a.rgba.clone())));
    ART.with(|c| *c.borrow_mut() = Some((a.clone(), img.clone())));
    Some(img)
}

fn apply(sessions: Vec<MediaSession>) {
    let chosen = CHOSEN.with(|c| c.borrow().clone());
    if !chosen.is_empty() && !sessions.iter().any(|s| s.app_id == chosen) {
        CHOSEN.with(|c| c.borrow_mut().clear());
    }
    let sources: Vec<MediaSource> = sessions
        .iter()
        .map(|s| MediaSource {
            app_id: s.app_id.clone(),
            title: s.title.clone(),
            artist: s.artist.clone(),
            playing: s.playing,
            current: s.current,
        })
        .collect();
    let picked = pick(&sessions).cloned();
    LAST.with(|l| *l.borrow_mut() = sessions);
    let prev = media();
    let next = match picked {
        None => Media {
            sources,
            ..Default::default()
        },
        Some(s) => {
            let mut next = Media {
                active: true,
                title: s.title,
                artist: s.artist,
                album: s.album,
                app: s.app_id,
                playing: s.playing,
                position: s.position,
                duration: s.duration,
                sampled_at: now_ms(),
                art: art_of(&s.artwork),
                sources,
            };
            // The position is extrapolated between events: keep the old sample while it still
            // predicts the session's position, so an event that changes nothing renders nothing.
            let same = next.app == prev.app
                && next.title == prev.title
                && next.playing == prev.playing
                && next.duration == prev.duration;
            if same && (next.position - media_position()).abs() < 1.5 {
                next.position = prev.position;
                next.sampled_at = prev.sampled_at;
            }
            next
        }
    };
    let player_changed = next.app != prev.app || next.playing != prev.playing;
    MEDIA.with(|m| m.update_if_changed(|m| *m = next));
    sync_clock();
    // The player's own volume follows the player shown (and a session that starts playing).
    if player_changed {
        rt::post(crate::services::audio_mixer::refresh_player);
    }
}

/// Reads the sessions on a worker; a change during the read reads once more after it.
fn request_read() {
    if USERS.with(Cell::get) == 0 {
        return;
    }
    if READING.with(|r| r.replace(true)) {
        DIRTY.with(|d| d.set(true));
        return;
    }
    rt::spawn(read_sessions, |sessions| {
        READING.with(|r| r.set(false));
        if dock_covered() {
            // Shown when the dock comes back into view.
            LAST.with(|l| *l.borrow_mut() = sessions);
        } else {
            apply(sessions);
        }
        if DIRTY.with(|d| d.replace(false)) {
            request_read();
        }
    });
}

/// The sessions follow Windows' own media events (a session opened or closed, the current one, the
/// track, play/pause, a seek), as the Windows media flyout does: no polling. Returns the release.
pub fn use_media() -> Unsub {
    if USERS.with(|u| u.replace(u.get() + 1)) == 0 {
        on_sessions_change(|| rt::post(request_read));
        if !COVERED_HOOK.with(|h| h.replace(true)) {
            std::mem::forget(on_dock_covered_change(|| {
                sync_clock();
                // Shows the latest state at once when the dock comes back into view.
                if !dock_covered() && USERS.with(Cell::get) > 0 {
                    let last = LAST.with(|l| l.borrow().clone());
                    apply(last);
                }
            }));
        }
        request_read();
    }
    let released = Cell::new(false);
    Box::new(move || {
        if released.replace(true) {
            return;
        }
        if USERS.with(|u| {
            u.set(u.get() - 1);
            u.get()
        }) == 0
        {
            rt::spawn_detached(stop_watching);
            sync_clock();
        }
    })
}

fn act(action: MediaAction) {
    let app = media().app;
    if app.is_empty() {
        return;
    }
    // The new state arrives with the session's own PlaybackInfoChanged event.
    rt::spawn_detached(move || {
        control(&app, action);
    });
}

pub fn play_pause() {
    act(MediaAction::Toggle);
}
pub fn next_track() {
    act(MediaAction::Next);
}
pub fn previous_track() {
    act(MediaAction::Previous);
}

/// The epoch ms at which the extrapolated position reaches its next whole second.
fn next_second(now: f64) -> Option<f64> {
    let m = media();
    if !m.playing {
        return None;
    }
    let position = m.position + (now - m.sampled_at) / 1000.0;
    let next = position.floor() + 1.0;
    if m.duration > 0.0 && next > m.duration {
        return None;
    }
    Some(m.sampled_at + (next - m.position) * 1000.0)
}

/// Ticks each whole second played, only while something plays and the dock is seen, so progress
/// bars and times move between the session's timeline events.
fn sync_clock() {
    let run = media().playing && USERS.with(Cell::get) > 0 && !dock_covered();
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        if run {
            match c.as_ref() {
                Some(sub) => sub.update(),
                None => {
                    *c = Some(on_clock(
                        Rc::new(|now, covered| if covered { None } else { next_second(now) }),
                        |_| MEDIA_CLOCK.with(|t| t.update(|t| *t += 1)),
                    ))
                }
            }
        } else if let Some(sub) = c.take() {
            sub.cancel();
        }
    });
}

/// Seconds played now, extrapolated from the last sample while playing.
pub fn media_position() -> f64 {
    let m = media();
    if m.duration <= 0.0 {
        return 0.0;
    }
    let elapsed = if m.playing {
        (now_ms() - m.sampled_at) / 1000.0
    } else {
        0.0
    };
    (m.position + elapsed).min(m.duration)
}

/// Shows another app's session (the flyout's arrows, the menu's player list).
pub fn select_source(app_id: &str) {
    CHOSEN.with(|c| *c.borrow_mut() = app_id.to_string());
    let last = LAST.with(|l| l.borrow().clone());
    apply(last);
}

/// Steps through the sessions, as the arrows of the Windows media flyout.
pub fn cycle_source(step: i32) {
    let m = media();
    let n = m.sources.len() as i32;
    if n < 2 {
        return;
    }
    let index = m
        .sources
        .iter()
        .position(|s| s.app_id == m.app)
        .map_or(-1, |i| i as i32);
    let next = ((index + step) % n + n) % n;
    select_source(&m.sources[next as usize].app_id.clone());
}

fn basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The program behind a session's AppUserModelID, lower-cased; "" when the shell knows none.
pub(crate) fn program_of(app_id: &str) -> String {
    if app_id.to_lowercase().ends_with(".exe") {
        let p = program_of_app_id(basename(app_id));
        if p.is_empty() { app_id.to_lowercase() } else { p }
    } else {
        program_of_app_id(app_id)
    }
}

fn running_app(app_id: &str) -> Option<RunningApp> {
    let apps = desktop().apps;
    let key = format!("shell:appsfolder\\{app_id}").to_lowercase();
    if let Some(a) = apps.iter().find(|a| a.key == key) {
        return Some(a.clone());
    }
    let program = program_of(app_id);
    let exe = basename(if program.is_empty() { app_id } else { &program }).to_lowercase();
    apps.into_iter().find(|a| basename(&a.program) == exe)
}

/// The player's name as Start lists it ("Spotify", "Google Chrome"), else its running app or exe name.
pub fn source_name(app_id: &str) -> String {
    if let Some(n) = NAMES.with(|n| n.borrow().get(app_id).cloned()) {
        return n;
    }
    let mut name = item_strings(&format!("shell:AppsFolder\\{app_id}"), &[PKEY_DISPLAY_NAME]).remove(0);
    if name.is_empty() {
        name = running_app(app_id).map(|a| a.name).unwrap_or_default();
    }
    if name.is_empty() {
        let base = basename(app_id);
        let base = base.rsplit_once('!').map_or(base, |(_, b)| b);
        name = base
            .strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".EXE"))
            .unwrap_or(base)
            .to_string();
    }
    NAMES.with(|n| n.borrow_mut().insert(app_id.to_string(), name.clone()));
    name
}

/// Brings the player forward (the Windows flyout's title click), or starts it if no window is open.
pub fn open_player(app_id: Option<&str>) {
    let app_id = app_id.map_or_else(|| media().app, str::to_string);
    if app_id.is_empty() {
        return;
    }
    if let Some(target) = running_app(&app_id).and_then(|a| a.recent.first().copied()) {
        focus_window(target);
        return;
    }
    let program = program_of(&app_id);
    if app_id.to_lowercase().ends_with(".exe") && !program.is_empty() {
        launch(&program);
    } else {
        launch(&format!("shell:AppsFolder\\{app_id}"));
    }
}

/// The player's own icon, as the Windows media flyout shows beside its name and when a track has
/// no artwork.
pub fn player_icon(app_id: &str, size: f32) -> Option<Rc<Pixels>> {
    if app_id.is_empty() {
        return None;
    }
    if app_id.to_lowercase().ends_with(".exe") {
        let program = program_of(app_id);
        return icon_for(if program.is_empty() { app_id } else { &program }, size);
    }
    icon_for(&format!("shell:AppsFolder\\{app_id}"), size)
}
