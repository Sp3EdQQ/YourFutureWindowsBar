//! What Tarve's `onSystemMediaSessionsChange` and `controlSystemMediaSession` do: the media sessions
//! Windows knows (GlobalSystemMediaTransportControlsSessionManager, what the Windows media flyout
//! shows), followed through their own events, and their transport controls.
//!
//! Reads block on WinRT calls, so they run on the worker pool (rt::spawn); the events only say
//! "read again" to the UI thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::DataReader;

use super::shell_icon::Rgba;
use super::wic::decode_bytes;

/// One app's media session, as Windows reports it.
#[derive(Clone, Debug)]
pub struct MediaSession {
    pub app_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    /// The session Windows routes media keys to.
    pub current: bool,
    /// Seconds played, as of the read (extrapolated from the session's last timeline update).
    pub position: f64,
    /// Seconds; 0 when the session publishes no timeline.
    pub duration: f64,
    /// The track's thumbnail, decoded; shared between reads while the track stays.
    pub artwork: Option<Arc<Rgba>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAction {
    Toggle,
    Next,
    Previous,
}

/// The manager and the event registrations, shared by the worker threads.
struct Watch {
    manager: Manager,
    tokens: Vec<EventRegistrationToken>,
    /// Per session (by AppUserModelID): the session and its three event tokens.
    sessions: Vec<(String, Session, [EventRegistrationToken; 3])>,
}

fn watch() -> &'static Mutex<Option<Watch>> {
    static WATCH: OnceLock<Mutex<Option<Watch>>> = OnceLock::new();
    WATCH.get_or_init(|| Mutex::new(None))
}

/// The last artwork per app: (track signature, picture).
type ArtworkCache = Mutex<HashMap<String, (String, Option<Arc<Rgba>>)>>;

fn artwork_cache() -> &'static ArtworkCache {
    static CACHE: OnceLock<ArtworkCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Called (on any thread) when a session event arrives: the UI thread reads again.
static NOTIFY: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

fn notify() {
    if let Some(f) = NOTIFY.get() {
        f();
    }
}

fn manager() -> Option<Manager> {
    let mut w = watch().lock().unwrap_or_else(|e| e.into_inner());
    if w.is_none() {
        let manager = Manager::RequestAsync().ok()?.get().ok()?;
        let mut tokens = Vec::new();
        if let Ok(t) = manager.SessionsChanged(&handler()) {
            tokens.push(t);
        }
        if let Ok(t) = manager.CurrentSessionChanged(&handler()) {
            tokens.push(t);
        }
        *w = Some(Watch {
            manager,
            tokens,
            sessions: Vec::new(),
        });
    }
    w.as_ref().map(|w| w.manager.clone())
}

/// Registers the track, play/pause and timeline events of sessions not yet followed, and drops the
/// ones that went away.
fn follow(sessions: &[(String, Session)]) {
    let mut w = watch().lock().unwrap_or_else(|e| e.into_inner());
    let Some(w) = w.as_mut() else { return };
    w.sessions.retain(|(id, s, tokens)| {
        let keep = sessions.iter().any(|(i, _)| i == id);
        if !keep {
            let _ = s.RemoveMediaPropertiesChanged(tokens[0]);
            let _ = s.RemovePlaybackInfoChanged(tokens[1]);
            let _ = s.RemoveTimelinePropertiesChanged(tokens[2]);
        }
        keep
    });
    for (id, s) in sessions {
        if w.sessions.iter().any(|(i, _, _)| i == id) {
            continue;
        }
        let tokens = [
            s.MediaPropertiesChanged(&handler()).unwrap_or_default(),
            s.PlaybackInfoChanged(&handler()).unwrap_or_default(),
            s.TimelinePropertiesChanged(&handler()).unwrap_or_default(),
        ];
        w.sessions.push((id.clone(), s.clone(), tokens));
    }
}

/// An event handler that only says "read again".
fn handler<T: windows::core::RuntimeType + 'static, U: windows::core::RuntimeType + 'static>() -> TypedEventHandler<T, U>
{
    TypedEventHandler::new(|_, _| {
        notify();
        Ok(())
    })
}

/// 100-ns ticks to seconds.
fn seconds(ticks: i64) -> f64 {
    ticks as f64 / 10_000_000.0
}

/// Now, as a WinRT DateTime (100-ns ticks since 1601).
fn now_ticks() -> i64 {
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    since_unix.as_nanos() as i64 / 100 + 116_444_736_000_000_000
}

/// The thumbnail's bytes, decoded at most 256 px a side.
fn read_artwork(
    props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Rgba> {
    let reference = props.Thumbnail().ok()?;
    let stream = reference.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 16 << 20 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size).ok()?.get().ok()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    decode_bytes(&bytes, 256)
}

fn read_session(s: &Session, current: &str) -> Option<MediaSession> {
    let app_id = s.SourceAppUserModelId().ok()?.to_string();
    let props = s.TryGetMediaPropertiesAsync().ok().and_then(|a| a.get().ok());
    let text = |f: Option<windows::core::HSTRING>| f.map(|h| h.to_string()).unwrap_or_default();
    let (title, artist, album) = match &props {
        Some(p) => (text(p.Title().ok()), text(p.Artist().ok()), text(p.AlbumTitle().ok())),
        None => Default::default(),
    };
    let playing = s.GetPlaybackInfo().ok().and_then(|i| i.PlaybackStatus().ok()) == Some(PlaybackStatus::Playing);
    let (mut position, mut duration) = (0.0, 0.0);
    if let Ok(t) = s.GetTimelineProperties() {
        let start = t.StartTime().map_or(0, |d| d.Duration);
        let end = t.EndTime().map_or(0, |d| d.Duration);
        duration = seconds(end - start).max(0.0);
        position = seconds(t.Position().map_or(0, |d| d.Duration) - start).max(0.0);
        // The session publishes its position on seeks and every few seconds: carry it on to now.
        if playing && let Ok(updated) = t.LastUpdatedTime() {
            let elapsed = seconds(now_ticks() - updated.UniversalTime);
            if elapsed > 0.0 && elapsed < 24.0 * 3600.0 {
                position += elapsed;
            }
        }
        if duration > 0.0 {
            position = position.min(duration);
        }
    }
    // The picture is read again only when the track changes.
    let signature = format!("{title}\u{1}{artist}\u{1}{album}");
    let cached = artwork_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&app_id)
        .cloned();
    let artwork = match cached {
        Some((sig, art)) if sig == signature => art,
        _ => {
            let art = props.as_ref().and_then(read_artwork).map(Arc::new);
            artwork_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(app_id.clone(), (signature, art.clone()));
            art
        }
    };
    Some(MediaSession {
        current: app_id == current,
        app_id,
        title,
        artist,
        album,
        playing,
        position,
        duration,
        artwork,
    })
}

/// Every session, in the order Windows lists them. Blocking: call it on the worker pool.
pub fn read_sessions() -> Vec<MediaSession> {
    let Some(manager) = manager() else { return Vec::new() };
    let current = manager
        .GetCurrentSession()
        .ok()
        .and_then(|s| s.SourceAppUserModelId().ok())
        .map(|h| h.to_string())
        .unwrap_or_default();
    let Ok(list) = manager.GetSessions() else {
        return Vec::new();
    };
    let sessions: Vec<(String, Session)> = list
        .into_iter()
        .filter_map(|s| Some((s.SourceAppUserModelId().ok()?.to_string(), s)))
        .collect();
    follow(&sessions);
    sessions.iter().filter_map(|(_, s)| read_session(s, &current)).collect()
}

/// Sets what a session event calls (on any thread); the caller then reads again.
pub fn on_sessions_change(f: impl Fn() + Send + Sync + 'static) {
    let _ = NOTIFY.set(Box::new(f));
}

/// Stops following the sessions (the last user went).
pub fn stop_watching() {
    let Some(w) = watch().lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    for (_, s, tokens) in w.sessions {
        let _ = s.RemoveMediaPropertiesChanged(tokens[0]);
        let _ = s.RemovePlaybackInfoChanged(tokens[1]);
        let _ = s.RemoveTimelinePropertiesChanged(tokens[2]);
    }
    if let [sessions, current] = &w.tokens[..] {
        let _ = w.manager.RemoveSessionsChanged(*sessions);
        let _ = w.manager.RemoveCurrentSessionChanged(*current);
    }
}

/// Play/pause, next or previous on the session of `app_id`. Blocking: call it on the worker pool.
pub fn control(app_id: &str, action: MediaAction) -> bool {
    let Some(manager) = manager() else { return false };
    let Ok(list) = manager.GetSessions() else { return false };
    let Some(session) = list
        .into_iter()
        .find(|s| s.SourceAppUserModelId().is_ok_and(|id| id == app_id))
    else {
        return false;
    };
    let op = match action {
        MediaAction::Toggle => session.TryTogglePlayPauseAsync(),
        MediaAction::Next => session.TrySkipNextAsync(),
        MediaAction::Previous => session.TrySkipPreviousAsync(),
    };
    op.ok().and_then(|o| o.get().ok()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real sessions (needs a Windows session with a player open).
    #[test]
    #[ignore]
    fn reads_the_sessions() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        for s in read_sessions() {
            eprintln!(
                "{} | {} — {} | playing {} current {} | {:.0}/{:.0}s | art {:?}",
                s.app_id,
                s.title,
                s.artist,
                s.playing,
                s.current,
                s.position,
                s.duration,
                s.artwork.as_ref().map(|a| (a.width, a.height))
            );
        }
    }
}
