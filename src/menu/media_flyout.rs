//! Port of `src/menu/media-flyout.tsx`: the media flyout over the now-playing tile, like the one
//! Windows 11 shows in quick settings: the player and its sessions, artwork, timeline, transport
//! buttons and the player's own volume (its audio session, never the master volume). It opens a moment after the pointer rests on the tile and stays
//! while the pointer is on the tile or on it.
//! The window takes no activation (the app in use keeps the keyboard), so Esc is not caught here.

use std::cell::RefCell;

use super::{FLUENT_FONT, menu_open, preview_open};
use crate::dock::{WIDGET_DRAG, dock_ui};
use crate::menu::hover_tip::hide_tip;
use crate::native::dock_window::{Area, DockWindow};
use crate::native::win32::{cursor_pos, monitor_at, window_rect};
use crate::rt::{self, TimerId};
use crate::services::audio_mixer::{
    PlayerVolume, player, player_volume, set_player_volume, toggle_player_mute, watch_player,
};
use crate::services::media::{
    MEDIA_CLOCK, cycle_source, media, media_position, next_track, open_player, play_pause, player_icon, previous_track,
    select_source, source_name,
};
use crate::theme::ui;
use crate::ui::controls::slider;
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, open};
use crate::ui::{
    Align, El, Fit, Justify, Length, Sides, StateStyle, TextAlign, Transform, column, image, label, pressable, row,
    view,
};
use crate::util::Unsub;
use crate::widgets::ui::glyphs;

const TITLE: &str = "WindowsBar Media";
const WIDTH: f32 = 340.0;
const ART: f32 = 84.0;
const GAP: f32 = 8.0;
const PANEL_ID: &str = "media-flyout-panel";

#[derive(Clone, Debug, PartialEq)]
struct Flyout {
    anchor: String,
    show_volume: bool,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    shown: bool,
    size: (f32, f32),
    scale: f32,
    area: Option<Area>,
    cursor_x: i32,
    hovered: String,
    show_timer: Option<TimerId>,
    leave_timer: Option<TimerId>,
    /// Last bounds sent, so a re-render that changes nothing does not move the window again.
    last_bounds: (i32, i32, i32, i32),
    /// The player's session lookup, held while the flyout shows.
    release_status: Option<Unsub>,
}

thread_local! {
    static FLYOUT: Store<Flyout> = Store::new(Flyout { anchor: String::new(), show_volume: true });
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn clear(slot: &mut Option<TimerId>) {
    if let Some(t) = slot.take() {
        rt::clear(t);
    }
}

fn time(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    let (h, m, ss) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{ss:02}")
    } else {
        format!("{m}:{ss:02}")
    }
}

fn fluent(code: u32, size: f32, color: &str) -> El {
    label(char::from_u32(code).unwrap_or(' ').to_string(), size, color).s(|s| s.font(FLUENT_FONT).line_height(1.0))
}

fn icon_button(size: f32, background: Option<&'static str>, disabled: bool, on_click: fn(), child: El) -> El {
    let mut b = pressable();
    if !disabled {
        b = b.on_click(on_click);
    }
    b.s(|s| {
        let s = s
            .w(size)
            .h(size)
            .radius(size / 2.0)
            .align(Align::Center)
            .justify(Justify::Center)
            .shrink(0)
            .opacity(if disabled { 0.35 } else { 1.0 })
            .bg(background.unwrap_or("rgba(var(--ink),0)"))
            .cursor(if disabled {
                crate::ui::Cursor::Default
            } else {
                crate::ui::Cursor::Pointer
            });
        if disabled {
            s
        } else {
            s.hover(
                StateStyle::new()
                    .bg(background.unwrap_or("rgba(var(--ink),0.08)"))
                    .transform(Transform::scale(1.05)),
            )
            .active(StateStyle::new().transform(Transform::scale(0.92)))
        }
    })
    .child(child)
}

fn nowrap(text: String, size: f32, color: &str) -> El {
    label(text, size, color).s(|s| s.nowrap().ellipsis().clip())
}

fn artwork() -> El {
    let m = media();
    if let Some(a) = m.art {
        return image(a.0, ART, ART, Fit::Cover).s(|s| s.radius(8).shrink(0));
    }
    let inner = match player_icon(&m.app, 48.0) {
        Some(icon) => image(icon, 44, 44, Fit::Contain).s(|s| s.radius(0)),
        // MusicNote.
        None => fluent(0xe8d6, 30.0, ui::MUTED),
    };
    view()
        .s(|s| {
            s.w(ART)
                .h(ART)
                .radius(8)
                .shrink(0)
                .bg("rgba(var(--ink),0.06)")
                .align(Align::Center)
                .justify(Justify::Center)
        })
        .child(inner)
}

/// The player's icon and name, with the arrows that page through sessions when there are several.
fn header() -> El {
    let m = media();
    let count = m.sources.len();
    let index = m.sources.iter().position(|s| s.app_id == m.app).map_or(0, |i| i + 1);
    let mut player = pressable().on_click(|| open_player(None)).s(|s| {
        s.row()
            .align(Align::Center)
            .gap(8)
            .flex(1)
            .min_w(0)
            .cursor(crate::ui::Cursor::Pointer)
            .radius(4)
    });
    if let Some(icon) = player_icon(&m.app, 16.0) {
        player = player.child(image(icon, 16, 16, Fit::Contain).s(|s| s.radius(0)));
    }
    let name = if m.app.is_empty() {
        String::new()
    } else {
        source_name(&m.app)
    };
    player = player.child(nowrap(name, 12.0, ui::MUTED).s(|s| s.flex(1)));
    let mut out = row().s(|s| s.align(Align::Center).gap(8).h(24)).child(player);
    if count > 1 {
        out = out.child(
            row()
                .s(|s| s.align(Align::Center).gap(2))
                .child(icon_button(
                    24.0,
                    None,
                    false,
                    || cycle_source(-1),
                    fluent(0xe76b, 10.0, ui::TEXT),
                ))
                .child(label(format!("{index}/{count}"), 11, ui::MUTED))
                .child(icon_button(
                    24.0,
                    None,
                    false,
                    || cycle_source(1),
                    fluent(0xe76c, 10.0, ui::TEXT),
                )),
        );
    }
    out
}

/// Moves with the media clock, which media_position() reads: once a second while playing.
fn timeline() -> Option<El> {
    let m = media();
    if m.duration <= 0.0 {
        return None;
    }
    let position = media_position();
    let ratio = (position / m.duration).min(1.0);
    Some(
        column()
            .s(|s| s.gap(4))
            .child(
                view()
                    .s(|s| s.h(4).radius(2).bg("rgba(var(--ink),0.14)"))
                    .child(view().s(|s| {
                        s.w(Length::Pct(((ratio * 1000.0).round() / 10.0) as f32))
                            .h(4)
                            .radius(2)
                            .bg(ui::BLUE)
                    })),
            )
            .child(
                row()
                    .s(|s| s.justify(Justify::Between))
                    .child(label(time(position), 11, ui::MUTED))
                    .child(label(time(m.duration), 11, ui::MUTED)),
            ),
    )
}

/// Volume0-3 (E992-E995) or Mute (E74F), the glyphs of the quick settings speaker button.
pub fn volume_glyph(level: u32, muted: bool) -> u32 {
    if muted {
        return 0xe74f;
    }
    match level {
        0 => 0xe992,
        1..=33 => 0xe993,
        34..=66 => 0xe994,
        _ => 0xe995,
    }
}

/// A slider's track that takes no input: the player's volume while no session is surely its.
pub fn disabled_track() -> El {
    view()
        .s(|s| s.h(20).w(Length::Pct(100.0)).justify(Justify::Center))
        .child(view().s(|s| {
            s.h(4)
                .radius(2)
                .margin(Sides::all(0.0).left(9.0).right(9.0))
                .bg("rgba(var(--ink),0.14)")
        }))
}

/// Why the player's slider is disabled, as a short line under it.
pub fn player_volume_note(v: &PlayerVolume) -> Option<&'static str> {
    match v {
        PlayerVolume::Found { .. } => None,
        PlayerVolume::Unknown => Some("Szukanie dźwięku odtwarzacza…"),
        PlayerVolume::None => Some("Brak dźwięku odtwarzacza w mikserze"),
        PlayerVolume::Ambiguous => Some("Kilka dźwięków pasuje do tego odtwarzacza"),
    }
}

/// The player's own volume, as its row in the volume mixer: only a session that is surely the
/// player's moves; otherwise the slider stays disabled (never the master volume instead).
fn volume() -> Option<El> {
    let v = player_volume();
    let (level, muted, enabled) = match &v {
        PlayerVolume::Found { level, muted, .. } => (*level, *muted, true),
        _ => (0, false, false),
    };
    let shown = if muted { 0 } else { level };
    let slider_el = if enabled {
        slider(shown as f64, 0.0, 100.0, 1.0, set_player_volume)
    } else {
        disabled_track()
    };
    let controls = row()
        .s(|s| s.align(Align::Center).gap(8))
        .child(icon_button(
            30.0,
            None,
            !enabled,
            toggle_player_mute,
            fluent(volume_glyph(shown, muted), 15.0, ui::TEXT),
        ))
        .child(view().s(|s| s.flex(1).min_w(0)).child(slider_el))
        .child(
            label(if enabled { shown.to_string() } else { "–".into() }, 12, ui::MUTED)
                .s(|s| s.w(26).text_align(TextAlign::End)),
        );
    let mut out = column().s(|s| s.gap(4)).child(controls);
    if let Some(note) = player_volume_note(&v) {
        out = out.child(nowrap(note.to_string(), 11.0, ui::MUTED).s(|s| s.padding((0.0, 38.0))));
    }
    if let Some(error) = player().error.filter(|_| enabled) {
        out = out.child(nowrap(error, 11.0, ui::DANGER).s(|s| s.padding((0.0, 38.0))));
    }
    Some(out)
}

/// Every player with a session, to switch which one the tile and the buttons follow.
fn sources() -> Option<El> {
    let m = media();
    if m.sources.len() < 2 {
        return None;
    }
    let mut list = column()
        .s(|s| s.gap(2))
        .child(view().s(|s| s.h(1).bg("rgba(var(--ink),0.07)").margin(Sides::all(0.0).bottom(4.0))));
    for (i, s) in m.sources.iter().enumerate() {
        let selected = s.app_id == m.app;
        let id = s.app_id.clone();
        let icon = match player_icon(&s.app_id, 16.0) {
            Some(icon) => image(icon, 16, 16, Fit::Contain).s(|s| s.radius(0)),
            None => fluent(0xe8d6, 14.0, ui::MUTED),
        };
        let text = if s.title.is_empty() {
            source_name(&s.app_id)
        } else if s.artist.is_empty() {
            s.title.clone()
        } else {
            format!("{} · {}", s.title, s.artist)
        };
        let mut item = pressable()
            // One app can hold several sessions: the index keeps the keys apart.
            .key(format!("{}#{i}", s.app_id))
            .on_click(move || select_source(&id))
            .s(|st| {
                st.row()
                    .align(Align::Center)
                    .gap(8)
                    .h(30)
                    .padding((0.0, 8.0))
                    .radius(6)
                    .cursor(crate::ui::Cursor::Pointer)
                    .bg(if selected {
                        "rgba(var(--ink),0.07)"
                    } else {
                        "rgba(var(--ink),0)"
                    })
                    .hover(StateStyle::new().bg("rgba(var(--ink),0.1)"))
            })
            .child(icon)
            .child(nowrap(text, 12.0, ui::TEXT).s(|s| s.flex(1)));
        if s.playing {
            item = item.child(fluent(0xe768, 10.0, ui::BLUE));
        }
        list = list.child(item);
    }
    Some(list)
}

fn flyout_view() -> El {
    let _ = MEDIA_CLOCK.with(|t| *t.get());
    let m = media();
    let active = m.active && !m.title.is_empty();
    // This view renders again when what blocks the flyout changes (a menu, the window preview,
    // edit mode, a drag) and when the dock lays out again (the tile may move).
    if STATE.with(|s| s.borrow().shown) {
        let block = blocked();
        rt::post(move || {
            if !STATE.with(|s| s.borrow().shown) {
                return;
            }
            if block { hide_media_flyout() } else { place() }
        });
    }
    let mut texts = column().s(|s| s.flex(1).min_w(0).gap(3)).child(
        nowrap(
            if active { m.title.clone() } else { "Nic nie gra".into() },
            14.0,
            ui::TEXT,
        )
        .s(|s| s.weight(650)),
    );
    if !m.artist.is_empty() {
        texts = texts.child(nowrap(m.artist.clone(), 12.0, ui::MUTED));
    }
    if !m.album.is_empty() && m.album != m.title {
        texts = texts.child(nowrap(m.album.clone(), 12.0, ui::MUTED).s(|s| s.opacity(0.8)));
    }
    let controls = row()
        .s(|s| s.align(Align::Center).justify(Justify::Center).gap(14))
        .child(icon_button(
            36.0,
            None,
            !active,
            previous_track,
            glyphs::previous(16.0, ui::TEXT),
        ))
        .child(icon_button(
            44.0,
            Some(ui::BLUE),
            !active,
            play_pause,
            if m.playing {
                glyphs::pause(18.0, "#fff")
            } else {
                glyphs::play(18.0, "#fff")
            },
        ))
        .child(icon_button(
            36.0,
            None,
            !active,
            next_track,
            glyphs::next(16.0, ui::TEXT),
        ));
    let show_volume = FLYOUT.with(|f| f.get().show_volume);
    let panel = column()
        .id(PANEL_ID)
        .on_pointer_move(|_| STATE.with(|s| clear(&mut s.borrow_mut().leave_timer)))
        .on_pointer_leave(check_pointer)
        .on_size(|w, h| rt::post(move || resized(w, h)))
        .s(|s| {
            s.align_self(Align::Start)
                .shrink(0)
                .w(WIDTH)
                .gap(10)
                .padding(12)
                .radius(12)
                .bg(crate::theme::menu_background())
                .border_width(1)
                .border_color(crate::theme::MENU_RIM)
        })
        .child(header())
        .child(
            row()
                .s(|s| s.gap(12).align(Align::Center))
                .child(
                    pressable()
                        .on_click(|| open_player(None))
                        .s(|s| s.cursor(crate::ui::Cursor::Pointer).radius(8))
                        .child(artwork()),
                )
                .child(texts),
        )
        .child(timeline())
        .child(controls)
        .child(if show_volume { volume() } else { None })
        .child(sources());
    view().child(panel)
}

fn resized(w: f32, h: f32) {
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.size = (w, h);
        s.shown
    });
    if shown {
        place();
    }
}

/// Above the dock, centred on the tile, kept on screen.
fn place() {
    let (win, (w, h), scale, area, cursor_x) = STATE.with(|s| {
        let s = s.borrow();
        (s.window.clone(), s.size, s.scale, s.area, s.cursor_x)
    });
    let (Some(win), Some(area)) = (win, area) else { return };
    if w <= 0.0 {
        return;
    }
    let anchor = FLYOUT.with(|f| f.get().anchor.clone());
    let width = (w * scale).ceil() as i32;
    let height = (h * scale).ceil() as i32;
    let gap = (GAP * scale).round() as i32;
    let center = DockWindow::node_center(&anchor).unwrap_or(cursor_x);
    let (x, y) = DockWindow::place_popup(Some(&anchor), width, height, gap, area, Some(center), 56.0);
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.last_bounds != (x, y, width, height);
        s.last_bounds = (x, y, width, height);
        changed
    });
    if changed {
        win.set_bounds(x, y, width, height);
    }
}

fn blocked() -> bool {
    menu_open() || preview_open() || dock_ui().editing || WIDGET_DRAG.with(|d| !d.get().source.is_empty())
}

fn pointer_inside() -> bool {
    let (win, shown) = STATE.with(|s| (s.borrow().window.clone(), s.borrow().shown));
    let (Some(win), true) = (win, shown) else { return false };
    let r = window_rect(win.hwnd());
    let (x, y) = cursor_pos();
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Closes a moment after the pointer left both the tile and the flyout (the moment covers the gap).
fn check_pointer() {
    let (shown, hovered) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear(&mut s.leave_timer);
        (s.shown, !s.hovered.is_empty())
    });
    if !shown || hovered || pointer_inside() {
        return;
    }
    let t = rt::set_timeout(300, || {
        let hovered = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.leave_timer = None;
            !s.hovered.is_empty()
        });
        if !hovered && !pointer_inside() {
            hide_media_flyout();
        }
    });
    STATE.with(|s| s.borrow_mut().leave_timer = Some(t));
}

fn window() -> Option<Window> {
    if let Some(w) = STATE.with(|s| s.borrow().window.clone()) {
        return Some(w);
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: (WIDTH + 40.0) as i32,
            height: 400,
            topmost: true,
            tool: true,
            no_activate: true,
            visible: false,
            ..Default::default()
        },
        flyout_view,
    );
    match made {
        Ok(w) => {
            STATE.with(|s| s.borrow_mut().window = Some(w.clone()));
            Some(w)
        }
        Err(error) => {
            crate::log::write(format_args!("[media-flyout] {error}"));
            None
        }
    }
}

/// Creates the flyout window once, hidden.
pub fn init_media_flyout() {
    let _ = window();
}

fn show_flyout(id: &str) {
    if blocked() || STATE.with(|s| s.borrow().hovered != id) {
        return;
    }
    let Some(win) = window() else { return };
    let (cx, cy) = cursor_pos();
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.scale = scale;
        s.area = Some(area);
        s.cursor_x = DockWindow::along(Some((cx, cy)), area);
        if s.release_status.is_none() {
            s.release_status = Some(watch_player());
        }
    });
    FLYOUT.with(|f| f.update_if_changed(|f| f.anchor = id.to_string()));
    hide_tip();
    // Laid out now, before placing, so it never flashes at the old size.
    win.render_now();
    if let Some(r) = win.rect_of(PANEL_ID) {
        STATE.with(|s| s.borrow_mut().size = (r.w, r.h));
    }
    STATE.with(|s| s.borrow_mut().shown = true);
    place();
    win.show(true);
    win.render_now();
}

pub fn hide_media_flyout() {
    let (release, win, shown) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear(&mut s.show_timer);
        clear(&mut s.leave_timer);
        let shown = std::mem::take(&mut s.shown);
        s.last_bounds = (0, 0, 0, 0);
        (s.release_status.take(), s.window.clone(), shown)
    });
    if let Some(r) = release {
        r();
    }
    FLYOUT.with(|f| f.update_if_changed(|f| f.anchor.clear()));
    if shown && let Some(w) = win {
        w.show(false);
    }
}

/// The flyout's content, for offscreen captures in development.
#[cfg(debug_assertions)]
pub fn capture_view() -> El {
    view().s(|s| s.padding(8)).child(flyout_view())
}

/// The flyout window, for screenshots in development.
#[cfg(debug_assertions)]
pub fn window_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    STATE.with(|s| s.borrow().window.as_ref().map(Window::hwnd))
}

pub fn media_flyout_open() -> bool {
    STATE.with(|s| s.borrow().shown)
}

/// The pointer entered (or left) a now-playing tile.
fn hover_media(id: &str, on: bool, delay: u64) {
    if !on {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.hovered == id {
                s.hovered.clear();
            }
            clear(&mut s.show_timer);
        });
        check_pointer();
        return;
    }
    let skip = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear(&mut s.leave_timer);
        if s.hovered == id {
            return true;
        }
        s.hovered = id.to_string();
        false
    });
    if skip {
        return;
    }
    let (shown, anchor) = (media_flyout_open(), FLYOUT.with(|f| f.get().anchor.clone()));
    if shown && anchor == id {
        return;
    }
    let id = id.to_string();
    let t = rt::set_timeout(if shown { 0 } else { delay }, move || {
        STATE.with(|s| s.borrow_mut().show_timer = None);
        show_flyout(&id);
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear(&mut s.show_timer);
        s.show_timer = Some(t);
    });
}

/// Wraps the now-playing tile so resting the pointer on it opens the flyout (`<MediaHover>`). `id`
/// must be unique in the dock (it anchors the flyout); `disabled` draws the child as is.
pub fn media_hover(child: El, id: &str, disabled: bool, show_volume: bool) -> El {
    if disabled {
        return child;
    }
    let (enter, leave) = (id.to_string(), id.to_string());
    view()
        .id(id)
        .on_pointer_move(move |_| {
            FLYOUT.with(|f| f.update_if_changed(|f| f.show_volume = show_volume));
            hover_media(&enter, true, 450);
        })
        .on_pointer_leave(move || hover_media(&leave, false, 0))
        .s(|s| s.row().align(Align::Center).shrink(0))
        .child(child)
}
