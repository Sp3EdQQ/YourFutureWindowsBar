//! Port of `src/menu/window-preview.tsx`: the taskbar's window thumbnails. Resting on the icon of
//! an open app shows a live DWM picture of each of its windows above the dock (a list of titles when
//! they do not fit); resting on one peeks that window, a click brings it forward, the X or a middle
//! click closes it. A click on an app with several windows opens the same list and keeps it up.
//! Files dragged over an icon open its previews; resting on a card brings that window forward.
//! An app's thumbnail toolbar (ITaskbarList3 ThumbBar*) shows under its picture, its
//! SetThumbnailTooltip or the hovered button's tip in the card's header, and SetThumbnailClip
//! crops the picture (services/taskbar_host.rs).

use std::cell::RefCell;

use windows::Win32::Foundation::HWND;

use super::fluent_glyph;
use crate::config::{self, MultiWindowClick};
use crate::native::dock_window::{Area, DockWindow};
use crate::native::dwm::{Thumbnail, disable_transitions, exclude_from_peek, peek_window};
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::native::tray_host::click_thumb_button;
use crate::native::win32::{
    Rect, activate_window, client_rect_in_window, close_window, cursor_pos, foreground_window, from_key, monitor_at,
    visible_frame, window_rect,
};
use crate::rt::{self, TimerId};
use crate::services::icons::icon_for;
use crate::services::taskbar_host::{ThumbBar, ThumbButton, thumb_bar, thumb_button_image};
use crate::services::windows::{AppWindow, desktop, focus_window, schedule_refresh};
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::window::{Window, WindowOptions, on_any_press, open};
use crate::ui::{Align, El, Fit, Justify, StateStyle, image, label, pressable, row, view};

const TITLE: &str = "WindowsBar Preview";
// Fixed geometry: DWM paints each live thumbnail into a rectangle computed from these.
const BORDER: f32 = 1.0;
const PAD: f32 = 8.0;
const GAP: f32 = 8.0;
const CARD_PAD: f32 = 6.0;
const HEADER: f32 = 24.0;
/// Thumbnails share one height and take their window's shape, as on the taskbar.
const THUMB_H: f32 = 126.0;
const THUMB_W: f32 = 224.0;
/// Narrow (portrait) windows still leave room for a readable title.
const THUMB_MIN_W: f32 = 150.0;
const THUMB_MAX_W: f32 = 300.0;
const CARD_H: f32 = CARD_PAD + HEADER + CARD_PAD + THUMB_H + CARD_PAD;
/// Too many windows for one row of thumbnails: a list of titles instead, as the taskbar does.
const ROW_H: f32 = 36.0;
const LIST_W: f32 = 320.0;
const VK_ESCAPE: u32 = 0x1b;
/// The thumbnail toolbar's row under the picture, and one button of it.
const BAR_H: f32 = 32.0;
const BAR_BUTTON_W: f32 = 34.0;
const BAR_BUTTON_H: f32 = 28.0;

/// What the preview window draws.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shown {
    key: String,
    /// Thumbnail width per card, in logical px.
    widths: Vec<f32>,
    list: bool,
    /// Windows just closed from the preview: hidden until the next window scan drops them.
    closed: Vec<isize>,
    /// Some window has a thumbnail toolbar (ThumbBarAddButtons): every card gets its row, as on the taskbar.
    bar: bool,
    /// The thumbnail tooltip (button None) or toolbar button tip under the pointer, shown in its
    /// card's header; window 0 for none.
    tip: (isize, Option<u32>),
}

fn card_height(p: &Shown) -> f32 {
    CARD_H + if p.bar { BAR_H } else { 0.0 }
}

/// The buttons an app shows under its window's thumbnail (THBF_HIDDEN ones left out).
fn visible_buttons(bar: Option<&ThumbBar>) -> Vec<ThumbButton> {
    bar.map(|b| b.buttons.iter().filter(|b| b.flags & 0x8 == 0).cloned().collect())
        .unwrap_or_default()
}

/// The pointer is on a window's thumbnail (button None) or on one of its toolbar buttons.
fn show_tip(target: isize, button: Option<u32>, hovered: bool) {
    PREVIEW.with(|p| {
        let now = p.get().tip;
        if hovered {
            if now != (target, button) {
                p.update(|p| p.tip = (target, button));
            }
        } else if now == (target, button) {
            p.update(|p| p.tip = (0, None));
        }
    });
}

/// The text the header shows instead of the title: SetThumbnailTooltip's, or the hovered
/// button's tip (kept current by ThumbBarUpdateButtons).
fn tip_text(p: &Shown, target: isize) -> String {
    if p.tip.0 != target {
        return String::new();
    }
    let Some(bar) = thumb_bar(target) else {
        return String::new();
    };
    match p.tip.1 {
        None => bar.tooltip,
        Some(id) => bar
            .buttons
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.tip.clone())
            .unwrap_or_default(),
    }
}

fn click_thumb(target: isize, button: &ThumbButton) {
    // THBF_DISABLED, THBF_NONINTERACTIVE
    if button.flags & 0x11 != 0 {
        return;
    }
    click_thumb_button(target, button.id);
    // THBF_DISMISSONCLICK
    if button.flags & 0x2 != 0 {
        hide_preview(true);
    }
}

/// ITaskbarList3's thumbnail toolbar: the app's buttons, centred under the picture, as Explorer draws them.
fn thumb_bar_row(target: isize) -> El {
    let bar = thumb_bar(target);
    let scale = STATE.with(|s| s.borrow().scale);
    // Explorer draws every button at the small-icon size (SM_CXSMICON, 16 logical px), whatever
    // size the app's hIcon or image list has: Discord hands over 48 px icons.
    let size = (16.0 * scale).round() / scale;
    let mut buttons = row().s(|s| s.h(BAR_H).align(Align::Center).justify(Justify::Center).gap(2));
    if let Some(bar) = &bar {
        for b in visible_buttons(Some(bar)) {
            let picture = thumb_button_image(bar, &b);
            let inert = b.flags & 0x11 != 0;
            let plain = inert || b.flags & 0x4 != 0;
            let (id, flags) = (b.id, b.flags);
            buttons = buttons.child(
                pressable()
                    .key(format!("thumb-{id}"))
                    .on_hover(move |h| show_tip(target, Some(id), h))
                    .on_click(move || click_thumb(target, &b))
                    .s(move |s| {
                        let s = s
                            .w(BAR_BUTTON_W)
                            .h(BAR_BUTTON_H)
                            .radius(4)
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .opacity(if flags & 0x1 != 0 { 0.4 } else { 1.0 });
                        if plain {
                            s
                        } else {
                            s.hover(StateStyle::new().bg("rgba(var(--ink),0.12)"))
                        }
                    })
                    .child(picture.map(|img| image(img.0.clone(), size, size, Fit::Contain).s(|s| s.radius(0)))),
            );
        }
    }
    buttons
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    /// The window in front before a click opened the list: it gets the keyboard back when the list goes.
    before_list: Option<HWND>,
    thumbs: Vec<Thumbnail>,
    show_timer: Option<TimerId>,
    leave_timer: Option<TimerId>,
    peek_timer: Option<TimerId>,
    relayout_timer: Option<TimerId>,
    /// Where the preview opens, along the dock (physical px): the icon's centre.
    anchor_x: i32,
    /// Opened by a click on the icon: stays until picked or dismissed, not by the pointer leaving.
    pinned: bool,
    scale: f32,
    area: Option<Area>,
    /// The app icon under the pointer, as reported by the icons' hover events.
    hovered_key: String,
    peeking: bool,
    /// Last bounds given to the window, so a relayout that changes nothing sends nothing.
    placed: (i32, i32, i32, i32),
    /// The card or row under the pointer.
    hovered_window: Option<isize>,
    /// The app icon files are being dragged over (they open its previews).
    drag_key: String,
    /// The card or row files are being dragged over, and the timer that brings its window forward.
    drag_card: Option<isize>,
    drag_card_timer: Option<TimerId>,
}

thread_local! {
    static PREVIEW: Store<Shown> = Store::default();
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn shown() -> Shown {
    PREVIEW.with(|p| p.get().clone())
}

fn clear_timer(slot: &mut Option<TimerId>) {
    if let Some(t) = slot.take() {
        rt::clear(t);
    }
}

fn preview_hwnd() -> Option<HWND> {
    STATE.with(|s| s.borrow().window.as_ref().map(Window::hwnd))
}

fn windows_of(key: &str, closed: &[isize]) -> Vec<AppWindow> {
    desktop()
        .apps
        .into_iter()
        .find(|a| a.key == key)
        .map(|a| a.windows)
        .unwrap_or_default()
        .into_iter()
        .filter(|w| !closed.contains(&w.hwnd))
        .collect()
}

fn start_peek(target: isize) {
    STATE.with(|s| clear_timer(&mut s.borrow_mut().peek_timer));
    let timer = rt::set_timeout(350, move || {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.peek_timer = None;
            s.peeking = true;
        });
        // Exclusion keeps a window visible, but only keep_visible keeps it above the peek target.
        if let Some(dock) = DockWindow::handle() {
            exclude_from_peek(dock);
        }
        peek_window(Some(from_key(target)), preview_hwnd());
    });
    STATE.with(|s| s.borrow_mut().peek_timer = Some(timer));
}

fn stop_peek() {
    let was = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.peek_timer);
        std::mem::take(&mut s.peeking)
    });
    if was {
        peek_window(None, None);
    }
}

/// Closes one window and keeps the preview up for the others, as the taskbar does.
fn close_from_preview(target: isize) {
    stop_peek();
    close_window(from_key(target));
    PREVIEW.with(|p| p.update(|p| p.closed.push(target)));
    // A window that asks first (unsaved changes) is still there afterwards: show it again.
    rt::set_timeout(2500, move || {
        PREVIEW.with(|p| p.update(|p| p.closed.retain(|&h| h != target)))
    });
    schedule_refresh();
    layout();
}

fn close_button(target: isize) -> El {
    // Windows 11's thumbnail close button: a small square with the ChromeClose glyph, red on hover.
    pressable()
        .on_click(move || close_from_preview(target))
        .s(|s| {
            s.w(24)
                .h(24)
                .radius(4)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
                .opacity(0)
                .group_hover(StateStyle::new().opacity(1))
                .hover(StateStyle::new().bg("#c42b1c"))
        })
        .child(fluent_glyph(0xe8bb, 10.0, "#ffffff"))
}

fn hover_window(target: isize, hovered: bool) {
    if hovered {
        STATE.with(|s| s.borrow_mut().hovered_window = Some(target));
        start_peek(target);
    } else {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.hovered_window == Some(target) {
                s.hovered_window = None;
            }
        });
        stop_peek();
    }
}

fn pick(target: isize) {
    stop_peek();
    hide_preview(true);
    focus_window(target);
}

fn icon(exe: &str) -> Option<El> {
    icon_for(exe, 16.0).map(|px| image(px, 16, 16, Fit::Contain).s(|s| s.radius(0).shrink(0)))
}

fn title_label(text: &str) -> El {
    label(text.to_string(), 12, ui::TEXT).s(|s| s.flex(1).min_w(0).nowrap().ellipsis().clip())
}

fn card(p: &Shown, win: &AppWindow, exe: &str, width: f32) -> El {
    let target = win.hwnd;
    let tip = tip_text(p, target);
    let height = card_height(p);
    pressable()
        .key(target.to_string())
        .on_hover(move |h| hover_window(target, h))
        .on_click(move || pick(target))
        .on_file_drag_enter(move |_| drag_over_card(target, true))
        .on_file_drag_leave(move || drag_over_card(target, false))
        // Middle click on a card closes its window, as on the taskbar's thumbnails.
        .on_middle_click(move || close_from_preview(target))
        .s(|s| {
            s.w(width + CARD_PAD * 2.0)
                .h(height)
                .padding(CARD_PAD)
                .gap(CARD_PAD)
                .radius(8)
                .cursor(crate::ui::Cursor::Pointer)
                .group()
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
        })
        .child(
            row()
                .s(|s| s.h(HEADER).align(Align::Center).gap(8))
                .child(icon(exe))
                .child(title_label(if tip.is_empty() { &win.title } else { &tip }))
                .child(close_button(target)),
        )
        // DWM draws the live window here; nothing painted under it, so no frame shows around it.
        .child(
            view()
                .on_pointer_move(move |_| show_tip(target, None, true))
                .on_pointer_leave(move || show_tip(target, None, false))
                .s(|s| s.w(width).h(THUMB_H)),
        )
        .child(p.bar.then(|| thumb_bar_row(target)))
}

fn list_row(win: &AppWindow, exe: &str) -> El {
    let target = win.hwnd;
    pressable()
        .key(target.to_string())
        .on_hover(move |h| hover_window(target, h))
        .on_click(move || pick(target))
        .on_file_drag_enter(move |_| drag_over_card(target, true))
        .on_file_drag_leave(move || drag_over_card(target, false))
        .on_middle_click(move || close_from_preview(target))
        .s(|s| {
            s.w(LIST_W)
                .h(ROW_H)
                .padding((0.0, 7.0, 0.0, 10.0))
                .row()
                .align(Align::Center)
                .gap(10)
                .radius(6)
                .cursor(crate::ui::Cursor::Pointer)
                .group()
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
        })
        .child(icon(exe))
        .child(title_label(&win.title))
        .child(close_button(target))
}

fn preview_view() -> El {
    let p = shown();
    let app = desktop().apps.into_iter().find(|a| a.key == p.key);
    let windows = windows_of(&p.key, &p.closed);
    let mut panel = view()
        .on_pointer_move(|_| check_pointer())
        .on_pointer_leave(check_pointer)
        .on_size(|_, _| rt::post(layout))
        .s(|s| {
            let s = if p.list { s.column().gap(2) } else { s.row().gap(GAP) };
            s.align_self(Align::Start)
                .padding(PAD)
                .radius(12)
                .bg(crate::theme::menu_background())
                .border_width(BORDER)
                .border_color(crate::theme::MENU_RIM)
        });
    if let Some(app) = app {
        for (i, w) in windows.iter().enumerate() {
            panel = panel.child(if p.list {
                list_row(w, &app.exe)
            } else {
                card(&p, w, &app.exe, p.widths.get(i).copied().unwrap_or(THUMB_W))
            });
        }
    }
    view().child(panel)
}

fn pointer_inside_preview() -> bool {
    let (Some(h), open) = (preview_hwnd(), !shown().key.is_empty()) else {
        return false;
    };
    if !open {
        return false;
    }
    let r = window_rect(h);
    let (x, y) = cursor_pos();
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// The visible part of a window (its invisible resize borders cropped), and its size.
/// A source window's crop (window coordinates) and visible size (physical px).
type Shape = (Option<Rect>, f32, f32);

fn shape_of(t: &Thumbnail) -> Shape {
    let source = t.source.0 as isize;
    // SetThumbnailClip: only that part of the client area, as Explorer shows it.
    let clip = thumb_bar(source)
        .and_then(|b| b.clip)
        .and_then(|c| client_rect_in_window(from_key(source), c));
    match clip.or_else(|| visible_frame(from_key(source))) {
        Some(c) => (Some(c), (c.right - c.left) as f32, (c.bottom - c.top) as f32),
        None => {
            let (w, h) = t.source_size();
            (None, w as f32, h as f32)
        }
    }
}

/// Sizes and places the window above its icon, then lays the live thumbnails into their cards.
fn layout() {
    let p = shown();
    let Some(window) = STATE.with(|s| s.borrow().window.clone()) else {
        return;
    };
    if p.key.is_empty() {
        return;
    }
    let windows = windows_of(&p.key, &p.closed);
    if windows.is_empty() {
        hide_preview(true);
        return;
    }
    let (scale, area, anchor_x) = STATE.with(|s| (s.borrow().scale, s.borrow().area, s.borrow().anchor_x));
    let Some(area) = area else { return };
    let gap = (8.0 * scale).round() as i32;
    let room = area.width as f32 / scale - 16.0;
    let sources: Vec<isize> = windows.iter().map(|w| w.hwnd).collect();
    let bar = sources
        .iter()
        .any(|&s| !visible_buttons(thumb_bar(s).as_ref()).is_empty());
    PREVIEW.with(|p| p.update_if_changed(|p| p.bar = bar));
    let dest = window.hwnd();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let same =
            s.thumbs.len() == sources.len() && s.thumbs.iter().zip(&sources).all(|(t, &h)| t.source.0 as isize == h);
        if !same {
            // The window may have gone between the scan and now: its card shows no picture.
            s.thumbs = sources
                .iter()
                .filter_map(|&h| Thumbnail::new(dest, from_key(h)))
                .collect();
        }
    });
    let shapes: Vec<(isize, Shape)> = STATE.with(|s| {
        s.borrow()
            .thumbs
            .iter()
            .map(|t| (t.source.0 as isize, shape_of(t)))
            .collect()
    });
    let shape_for = |h: isize| shapes.iter().find(|(s, _)| *s == h).map(|(_, shape)| *shape);
    let widths: Vec<f32> = sources
        .iter()
        .map(|&h| {
            let natural = match shape_for(h) {
                Some((_, w, hh)) if w > 0.0 && hh > 0.0 => THUMB_H * w / hh,
                _ => THUMB_W,
            };
            natural.clamp(THUMB_MIN_W, THUMB_MAX_W).round()
        })
        .collect();
    let row_width = (BORDER + PAD) * 2.0
        + widths.iter().map(|w| w + CARD_PAD * 2.0).sum::<f32>()
        + GAP * (widths.len() as f32 - 1.0);
    let list = row_width > room;
    PREVIEW.with(|s| {
        s.update_if_changed(|s| {
            s.list = list;
            if !list {
                s.widths = widths.clone();
            }
        })
    });
    let n = windows.len() as f32;
    let width = ((if list { (BORDER + PAD) * 2.0 + LIST_W } else { row_width }) * scale).ceil() as i32;
    let height = ((if list {
        (BORDER + PAD) * 2.0 + n * ROW_H + 2.0 * (n - 1.0)
    } else {
        CARD_H + if bar { BAR_H } else { 0.0 } + (BORDER + PAD) * 2.0
    }) * scale)
        .ceil() as i32;
    // Centred on the app's icon, as the taskbar does, wherever on the icon the pointer was.
    let (x, y) = DockWindow::place_popup(None, width, height, gap, area, Some(anchor_x), 80.0);
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.placed != (x, y, width, height);
        s.placed = (x, y, width, height);
        changed
    });
    if changed {
        window.set_bounds(x, y, width, height);
    }
    let mut left = (BORDER + PAD + CARD_PAD) * scale;
    STATE.with(|s| {
        let s = s.borrow();
        for (i, &source) in sources.iter().enumerate() {
            let box_w = widths[i] * scale;
            if let Some(t) = s.thumbs.iter().find(|t| t.source.0 as isize == source)
                && let Some((crop, sw, sh)) = shape_for(source)
            {
                let box_h = THUMB_H * scale;
                let fit = if sw > 0.0 && sh > 0.0 {
                    (box_w / sw).min(box_h / sh).min(1.0)
                } else {
                    1.0
                };
                let w = if sw > 0.0 { sw } else { box_w } * fit;
                let h = if sh > 0.0 { sh } else { box_h } * fit;
                let x0 = left + (box_w - w) / 2.0;
                let y0 = (BORDER + PAD + CARD_PAD + HEADER + CARD_PAD) * scale + (box_h - h) / 2.0;
                let dest = Rect {
                    left: x0.round() as i32,
                    top: y0.round() as i32,
                    right: (x0 + w).round() as i32,
                    bottom: (y0 + h).round() as i32,
                };
                t.update(dest, crop, !list);
            }
            left += box_w + (CARD_PAD * 2.0 + GAP) * scale;
        }
    });
}

/// Files dragged over an app's icon (resting for the hover time) open its previews; the drag's
/// own hover keeps them up while the files go on to a card.
pub fn drag_over_app(key: &str, hovered: bool) {
    if hovered {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            clear_timer(&mut s.leave_timer);
            s.drag_key = key.to_string();
        });
        let k = key.to_string();
        show_for(key, move || {
            STATE.with(|s| {
                let s = s.borrow();
                s.drag_key == k || s.drag_card.is_some()
            })
        });
        return;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.drag_key == key {
            s.drag_key.clear();
        }
    });
    drag_left();
}

/// Files left the icon or a card: the preview goes a moment later unless they came back.
fn drag_left() {
    if shown().key.is_empty() || STATE.with(|s| s.borrow().pinned) {
        return;
    }
    let timer = rt::set_timeout(300, || {
        let gone = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.leave_timer = None;
            s.drag_key.is_empty() && s.drag_card.is_none() && s.hovered_key.is_empty()
        });
        if gone {
            hide_preview(true);
        }
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.leave_timer);
        s.leave_timer = Some(timer);
    });
}

/// Files resting on a card for the hover time bring its window forward, as the taskbar's
/// thumbnails do.
fn drag_over_card(target: isize, hovered: bool) {
    STATE.with(|s| clear_timer(&mut s.borrow_mut().drag_card_timer));
    if !hovered {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.drag_card == Some(target) {
                s.drag_card = None;
            }
        });
        drag_left();
        return;
    }
    let timer = rt::set_timeout(crate::native::win32::mouse_hover_time() as u64, move || {
        let mine = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.drag_card_timer = None;
            if s.drag_card != Some(target) {
                return false;
            }
            s.drag_card = None;
            true
        });
        if mine {
            pick(target);
        }
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.drag_card = Some(target);
        clear_timer(&mut s.leave_timer);
        s.drag_card_timer = Some(timer);
    });
}

/// The preview stays while the pointer is on its icon or on the preview itself, and closes a
/// moment after it leaves both: the moment covers the gap between the dock and the preview.
fn check_pointer() {
    let stay = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.leave_timer);
        s.pinned || !s.hovered_key.is_empty()
    });
    if shown().key.is_empty() || stay || pointer_inside_preview() {
        return;
    }
    let timer = rt::set_timeout(300, || {
        let hovered = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.leave_timer = None;
            !s.hovered_key.is_empty()
        });
        if !hovered && !pointer_inside_preview() {
            hide_preview(true);
        }
    });
    STATE.with(|s| s.borrow_mut().leave_timer = Some(timer));
}

/// Creates the preview window once, hidden.
pub fn init_window_preview() {
    if STATE.with(|s| s.borrow().window.is_some()) {
        return;
    }
    let made = open(
        WindowOptions {
            title: TITLE.into(),
            width: ((BORDER + PAD) * 2.0 + (THUMB_W + CARD_PAD * 2.0) * 4.0 + GAP * 3.0) as i32,
            height: (CARD_H + (BORDER + PAD) * 2.0) as i32,
            topmost: true,
            tool: true,
            // Shown without taking the foreground, as the taskbar shows its thumbnails.
            no_activate: true,
            visible: false,
            ..Default::default()
        },
        preview_view,
    );
    let window = match made {
        Ok(w) => w,
        Err(error) => {
            crate::log::write(format_args!("[preview] {error}"));
            return;
        }
    };
    exclude_from_peek(window.hwnd());
    // Shows and hides at once: DWM's open/close animation held the preview back after the delay.
    disable_transitions(window.hwnd());
    window.on_key(|vk| {
        if vk == VK_ESCAPE {
            hide_preview(true);
        }
    });
    // A list opened by a click closes when something else is clicked (it lost the focus).
    window.on_activate(|active, _| {
        let (pinned, peeking) = STATE.with(|s| (s.borrow().pinned, s.borrow().peeking));
        if active || !pinned || (peeking && pointer_inside_preview()) {
            return;
        }
        hide_preview(true);
    });
    // The dock takes no activation: a press on it closes the list here, except on the app's own
    // icon, whose click (click_app) closes it.
    let own = window.hwnd();
    std::mem::forget(on_any_press(move |hwnd, target| {
        let pinned = STATE.with(|s| s.borrow().pinned);
        let key = shown().key;
        if hwnd == own || !pinned || key.is_empty() {
            return;
        }
        let anchor = format!("app:{key}");
        if DockWindow::pressed_on(&anchor, target.as_deref()) || DockWindow::pointer_on(&anchor) {
            return;
        }
        hide_preview(true);
    }));
    // Windows open, close, resize or minimize while a preview is up: the shell events keep the
    // cards' thumbnails in step (one layout per burst). The icon may have moved too.
    std::mem::forget(on_shell_event(|e| {
        if shown().key.is_empty() || matches!(e, ShellEvent::Setting { .. } | ShellEvent::Power) {
            return;
        }
        STATE.with(|s| clear_timer(&mut s.borrow_mut().relayout_timer));
        let timer = rt::set_timeout(60, || {
            STATE.with(|s| s.borrow_mut().relayout_timer = None);
            let key = shown().key;
            if key.is_empty() {
                return;
            }
            if let Some(x) = DockWindow::node_center(&format!("app:{key}")) {
                STATE.with(|s| s.borrow_mut().anchor_x = x);
            }
            layout();
        });
        STATE.with(|s| s.borrow_mut().relayout_timer = Some(timer));
    }));
    STATE.with(|s| s.borrow_mut().window = Some(window));
}

/// Places the preview for `key` above its icon and shows it, unless `still()` turned false.
fn show_for(key: &str, still: impl Fn() -> bool) {
    init_window_preview();
    let Some(window) = STATE.with(|s| s.borrow().window.clone()) else {
        return;
    };
    if !still() {
        return;
    }
    #[allow(unused_mut)]
    let (mut cx, mut cy) = cursor_pos();
    // Development: a capture simulates the pointer inside the dock, while the real one may be on
    // another screen; the preview then opens on the dock's screen.
    #[cfg(debug_assertions)]
    if std::env::var_os("WINDOWSBAR_RS_CAPTURE_PREVIEW").is_some()
        && let Some(dock) = DockWindow::handle()
    {
        let r = window_rect(dock);
        (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    }
    let (screen, _, scale) = monitor_at(cx, cy);
    let area = Area {
        x: screen.left,
        y: screen.top,
        width: screen.right - screen.left,
        height: screen.bottom - screen.top,
    };
    let icon_x = DockWindow::node_center(&format!("app:{key}"));
    let switched = shown().key != key;
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.scale = scale;
        s.area = Some(area);
        s.anchor_x = icon_x.unwrap_or_else(|| DockWindow::along(Some((cx, cy)), area));
        if switched {
            s.thumbs.clear();
        }
    });
    PREVIEW.with(|p| p.update_if_changed(|p| p.key = key.to_string()));
    // This app's cards render now, before the window moves and shows: no frame of the previous
    // app's cards (or of none) at the new place.
    window.render_now();
    layout();
    if !shown().key.is_empty() {
        window.show(true);
        window.render_now();
    }
}

/// A click on the icon of an app with several windows, as on the Windows taskbar: the list of its
/// windows opens and stays (whatever the hover setting) until a window is picked, the icon is
/// clicked again, Esc, or a click elsewhere. Returns false when the click should go on as usual.
pub fn click_app(key: &str) -> bool {
    STATE.with(|s| clear_timer(&mut s.borrow_mut().show_timer));
    if windows_of(key, &shown().closed).len() < 2 || config::get(|c| c.multi_window_click == MultiWindowClick::Recent) {
        hide_preview(true);
        return false;
    }
    if STATE.with(|s| s.borrow().pinned) && shown().key == key {
        hide_preview(true);
        return true;
    }
    STATE.with(|s| s.borrow_mut().pinned = true);
    show_for(key, || STATE.with(|s| s.borrow().pinned));
    // Focus lets a click elsewhere (focus loss) or Esc close it, like the taskbar's list.
    if STATE.with(|s| s.borrow().pinned) && shown().key == key {
        let before = foreground_window();
        let window = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.before_list = before;
            s.window.clone()
        });
        if let Some(w) = window {
            super::activate_popup(&w);
        }
    }
    true
}

/// The pointer entered (or left) an app icon.
pub fn hover_app(key: &str, hovered: bool) {
    if !hovered {
        // Leaving an icon cancels only that icon's pending preview, not one the pointer has
        // already started on the next icon.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.hovered_key == key {
                s.hovered_key.clear();
                clear_timer(&mut s.show_timer);
            }
        });
        check_pointer();
        return;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.show_timer);
        s.hovered_key = key.to_string();
    });
    check_pointer();
    let current = shown().key;
    if key == current {
        return;
    }
    // With a preview up, another icon takes over only if the pointer rests on it a moment, so
    // reaching for the first or last window across neighbouring icons keeps the preview.
    let delay = config::get(|c| c.preview_delay).max(0.0) as u64;
    let delay = if current.is_empty() { delay } else { delay.min(220) };
    let key = key.to_string();
    let timer = rt::set_timeout(delay, move || {
        let (hovered, pinned) = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.show_timer = None;
            (s.hovered_key == key, s.pinned)
        });
        // The pointer may have only crossed this icon on its way up to the open preview.
        if !hovered || pinned {
            return;
        }
        if !config::get(|c| c.hover_preview) || windows_of(&key, &shown().closed).is_empty() {
            hide_preview(true);
            return;
        }
        let k = key.clone();
        show_for(&key, move || {
            STATE.with(|s| s.borrow().hovered_key == k && !s.borrow().pinned)
        });
    });
    STATE.with(|s| s.borrow_mut().show_timer = Some(timer));
}

pub fn preview_open() -> bool {
    !shown().key.is_empty()
}

pub fn hide_preview(now: bool) {
    STATE.with(|s| clear_timer(&mut s.borrow_mut().show_timer));
    if !now {
        return;
    }
    stop_peek();
    let own = preview_hwnd();
    let (pinned, before) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        (std::mem::take(&mut s.pinned), s.before_list.take())
    });
    // Closed with Esc or a second click on the icon, the list still has the keyboard: give it back.
    if pinned
        && let (Some(own), Some(before)) = (own, before)
        && before != own
        && foreground_window() == Some(own)
    {
        activate_window(before);
    }
    if shown().key.is_empty() {
        return;
    }
    PREVIEW.with(|p| p.update(|p| p.key.clear()));
    let window = STATE.with(|s| {
        let mut s = s.borrow_mut();
        clear_timer(&mut s.leave_timer);
        s.thumbs.clear();
        s.placed = (0, 0, 0, 0);
        s.window.clone()
    });
    if let Some(w) = window {
        w.show(false);
    }
}

/// Tests: the preview window.
#[cfg(debug_assertions)]
pub fn window_hwnd() -> Option<HWND> {
    preview_hwnd()
}
