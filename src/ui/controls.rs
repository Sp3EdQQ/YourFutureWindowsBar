//! Tarve's controls the dock uses, drawn like their Windows 11 counterparts: Slider, Switch,
//! Input (plain text entry: caret, selection, clipboard), Select (a drop-down list) and Modal
//! (a dialog over the window). Lucide icons are in `lucide`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::text::{self, TextStyle};
use super::window::{current_rect_of, current_size, portal};
use super::{
    Align, Cursor, Easing, El, Justify, Key, Length, Prop, Sides, StateStyle, Transform, WhiteSpace, label, pressable,
    row, scroll, text as text_el, view,
};

const THUMB: f32 = 18.0;
const HEIGHT: f32 = 20.0;
/// The theme's accent (see `color::set_var`).
pub const ACCENT: &str = "var(--accent)";
const MUTED: &str = "var(--muted)";
const FLUENT: &str = "Segoe Fluent Icons, Segoe MDL2 Assets";

/// `<Slider value min max step onValueChange>`: a track filled up to the value and a round thumb.
/// A press anywhere on it moves the thumb there; dragging follows the pointer until the release,
/// wherever it goes. `on_change` gets each new value (stepped, clamped), once per change.
pub fn slider(value: f64, min: f64, max: f64, step: f64, on_change: impl Fn(f64) + 'static) -> El {
    let span = (max - min).max(f64::EPSILON);
    let ratio = ((value - min) / span).clamp(0.0, 1.0) as f32;
    let last = Rc::new(Cell::new(value));
    let on_change = Rc::new(on_change);
    let pct = Length::Pct(ratio * 100.0);
    view()
        .on_drag(move |e| {
            // The thumb's centre travels between the two ends, half a thumb in from each edge.
            let travel = (e.width - THUMB).max(1.0);
            let r = ((e.local_x - THUMB / 2.0) / travel).clamp(0.0, 1.0) as f64;
            let mut v = min + r * span;
            if step > 0.0 {
                v = min + ((v - min) / step).round() * step;
            }
            let v = v.clamp(min, max);
            if (v - last.get()).abs() > f64::EPSILON {
                last.set(v);
                on_change(v);
            }
        })
        .s(|s| {
            s.relative()
                .w(Length::Pct(100.0))
                .h(HEIGHT)
                .cursor(super::Cursor::Pointer)
                .group()
        })
        .child(
            view()
                .s(|s| s.absolute().left(THUMB / 2.0).right(THUMB / 2.0).top(0).bottom(0))
                // The track, and its filled part up to the value.
                .child(view().s(|s| {
                    s.absolute()
                        .left(0)
                        .right(0)
                        .top((HEIGHT - 4.0) / 2.0)
                        .h(4)
                        .radius(2)
                        .bg("rgba(var(--ink),0.28)")
                }))
                .child(view().s(|s| {
                    s.absolute()
                        .left(0)
                        .w(pct)
                        .top((HEIGHT - 4.0) / 2.0)
                        .h(4)
                        .radius(2)
                        .bg(ACCENT)
                }))
                // The thumb: a disc with the accent dot, which grows on hover and shrinks pressed.
                .child(
                    view()
                        .s(|s| {
                            s.absolute()
                                .left(pct)
                                .top((HEIGHT - THUMB) / 2.0)
                                .w(THUMB)
                                .h(THUMB)
                                .margin(Sides::all(0.0).left(-THUMB / 2.0))
                                .radius(THUMB / 2.0)
                                .bg("var(--knob)")
                                .border_width(1)
                                .border_color("rgba(var(--ink),0.12)")
                                .align(Align::Center)
                                .justify(Justify::Center)
                        })
                        .child(view().s(|s| {
                            s.w(10)
                                .h(10)
                                .radius(5)
                                .bg(ACCENT)
                                .transition(Prop::Transform, 120.0, Easing::EaseOut)
                                .group_hover(StateStyle::new().transform(Transform::scale(1.2)))
                        })),
                ),
        )
}

/// A box shadow from CSS-like values.
pub fn shadow(x: f32, y: f32, blur: f32, color: &str) -> super::Shadow {
    super::Shadow {
        x,
        y,
        blur,
        spread: 0.0,
        color: super::color::Color::parse(color).unwrap_or(super::color::Color::TRANSPARENT),
    }
}

// ---------------------------------------------------------------- Switch

/// `<Switch checked onCheckedChange disabled>`: the Windows 11 toggle switch, a pill whose knob
/// slides to the accent-filled "on" side. A disabled switch is faded and takes no clicks.
pub fn switch(checked: bool, disabled: bool, on_change: impl Fn(bool) + 'static) -> El {
    let knob = 12.0;
    let el = pressable().s(|s| {
        let s = s
            .w(40)
            .h(20)
            .radius(10)
            .shrink(0)
            .relative()
            .border_width(1)
            .group()
            .transition(Prop::Background, 120.0, Easing::EaseOut)
            .transition(Prop::BorderColor, 120.0, Easing::EaseOut);
        let s = if checked {
            s.bg(ACCENT).border_color(ACCENT)
        } else {
            s.bg("rgba(0,0,0,0.1)").border_color("rgba(var(--ink),0.6)")
        };
        let s = if disabled {
            s.opacity(0.4).cursor(Cursor::Default)
        } else {
            s.cursor(Cursor::Pointer)
        };
        if checked {
            s.hover(StateStyle::new().opacity(0.88))
        } else {
            s.hover(StateStyle::new().bg("rgba(var(--ink),0.06)"))
        }
    });
    let el = if disabled {
        el
    } else {
        el.on_click(move || on_change(!checked))
    };
    el.child(view().s(|s| {
        s.absolute()
            .top((18.0 - knob) / 2.0)
            .left(if checked { 40.0 - 2.0 - 4.0 - knob } else { 4.0 })
            .w(knob)
            .h(knob)
            .radius(knob / 2.0)
            .bg(if checked { "#ffffff" } else { "rgba(var(--ink),0.8)" })
            .transition(Prop::Left, 150.0, Easing::EaseOut)
            .transition(Prop::Transform, 120.0, Easing::EaseOut)
            .group_hover(StateStyle::new().transform(Transform::scale(1.17)))
    }))
}

// ---------------------------------------------------------------- Input

/// The editing state of one text field (by id): caret and selection in characters, how far the
/// text is scrolled, the focus, and the value as last edited (typing faster than a render).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditState {
    pub value: String,
    pub caret: usize,
    pub anchor: Option<usize>,
    pub scroll: f32,
    pub focused: bool,
}

impl EditState {
    /// The selected range (start < end), if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.caret).then(|| (a.min(self.caret), a.max(self.caret)))
    }
}

thread_local! {
    static EDITS: RefCell<HashMap<String, EditState>> = RefCell::new(HashMap::new());
    static OPEN_SELECT: RefCell<Option<String>> = const { RefCell::new(None) };
}

const VK_BACK: u32 = 0x08;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;
const VK_DELETE: u32 = 0x2E;

fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

fn word_right(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && !chars[i].is_whitespace() {
        i += 1;
    }
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// Replaces the selection (or inserts at the caret) with `text`.
fn replace_selection(st: &mut EditState, text: &str) {
    let mut chars: Vec<char> = st.value.chars().collect();
    let (a, b) = st.selection().unwrap_or((st.caret, st.caret));
    let insert: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
    let n = insert.len();
    chars.splice(a..b, insert);
    st.value = chars.into_iter().collect();
    st.caret = a + n;
    st.anchor = None;
}

/// Applies a key to a text field: caret moves (Ctrl by words, Shift selecting), Home/End,
/// Backspace/Delete (Ctrl: a word), Ctrl+A, Ctrl+C/X/V through `copy` and `paste`. True when the
/// key was the field's (Esc, Enter, Tab are not).
pub fn edit_key(st: &mut EditState, key: Key, copy: &dyn Fn(&str), paste: &dyn Fn() -> Option<String>) -> bool {
    let chars: Vec<char> = st.value.chars().collect();
    let n = chars.len();
    st.caret = st.caret.min(n);
    let selected = |st: &EditState| st.selection().map(|(a, b)| chars[a..b].iter().collect::<String>());
    let moved = |st: &mut EditState, to: usize| {
        if key.shift {
            st.anchor.get_or_insert(st.caret);
        } else {
            st.anchor = None;
        }
        st.caret = to.min(n);
    };
    match key.vk {
        VK_LEFT => {
            let to = match st.selection() {
                Some((a, _)) if !key.shift => a,
                _ if key.ctrl => word_left(&chars, st.caret),
                _ => st.caret.saturating_sub(1),
            };
            moved(st, to);
        }
        VK_RIGHT => {
            let to = match st.selection() {
                Some((_, b)) if !key.shift => b,
                _ if key.ctrl => word_right(&chars, st.caret),
                _ => (st.caret + 1).min(n),
            };
            moved(st, to);
        }
        VK_HOME => moved(st, 0),
        VK_END => moved(st, n),
        VK_BACK => {
            if st.selection().is_none() && st.caret > 0 {
                let from = if key.ctrl {
                    word_left(&chars, st.caret)
                } else {
                    st.caret - 1
                };
                st.anchor = Some(from);
            }
            replace_selection(st, "");
        }
        VK_DELETE => {
            if st.selection().is_none() && st.caret < n {
                let to = if key.ctrl {
                    word_right(&chars, st.caret)
                } else {
                    st.caret + 1
                };
                st.anchor = Some(to);
            }
            replace_selection(st, "");
        }
        0x41 if key.ctrl => {
            st.anchor = Some(0);
            st.caret = n;
        }
        0x43 if key.ctrl => {
            if let Some(t) = selected(st) {
                copy(&t);
            }
        }
        0x58 if key.ctrl => {
            if let Some(t) = selected(st) {
                copy(&t);
                replace_selection(st, "");
            }
        }
        0x56 if key.ctrl => {
            if let Some(t) = paste() {
                // One line: line breaks of a pasted block become spaces.
                let t = t.replace("\r\n", " ").replace(['\n', '\r'], " ");
                replace_selection(st, &t);
            }
        }
        _ => return false,
    }
    true
}

/// The text on the system clipboard.
pub fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::{HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        OpenClipboard(HWND::default()).ok()?;
        let read = || {
            let handle = GetClipboardData(13).ok()?; // CF_UNICODETEXT
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(text)
        };
        let out = read();
        let _ = CloseClipboard();
        out
    }
}

/// Puts `text` on the system clipboard.
pub fn set_clipboard_text(text: &str) {
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(global) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let ptr = GlobalLock(global) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(global);
                let _ = SetClipboardData(13, HANDLE(global.0));
            }
        }
        let _ = CloseClipboard();
    }
}

const INPUT_PAD: f32 = 11.0;
const INPUT_FONT: f32 = 14.0;

fn input_text_style(size: f32) -> TextStyle {
    TextStyle {
        size,
        white_space: WhiteSpace::Pre,
        ..TextStyle::default()
    }
}

/// What the field shows: the value, or dots for a password.
fn shown_text(value: &str, secret: bool) -> Vec<char> {
    if secret {
        vec!['\u{2022}'; value.chars().count()]
    } else {
        value.chars().collect()
    }
}

/// The caret offset (px) before each character boundary of `chars`.
fn boundaries(chars: &[char], size: f32) -> Vec<f32> {
    let ts = input_text_style(size);
    (0..=chars.len())
        .map(|i| text::advance(&chars[..i].iter().collect::<String>(), &ts))
        .collect()
}

/// The character boundary nearest to `x` px into the text.
fn index_at(xs: &[f32], x: f32) -> usize {
    let mut best = 0;
    for (i, &bx) in xs.iter().enumerate() {
        if (bx - x).abs() < (xs[best] - x).abs() {
            best = i;
        }
    }
    best
}

fn edit_update(id: &str, f: impl FnOnce(&mut EditState)) -> EditState {
    EDITS.with(|e| {
        let mut map = e.borrow_mut();
        let st = map.entry(id.to_string()).or_default();
        f(st);
        st.clone()
    })
}

/// Puts `value` in the text field `id`, caret at its end, even while it has the keyboard (a
/// field's own edits otherwise win over the value it is given).
pub fn set_input_value(id: &str, value: &str) {
    edit_update(id, |s| {
        s.value = value.to_string();
        s.caret = value.chars().count();
        s.anchor = None;
        s.scroll = 0.0;
    });
}

fn edit_get(id: &str) -> EditState {
    EDITS.with(|m| m.borrow().get(id).cloned()).unwrap_or_default()
}

/// What `<Input>` takes besides its value: `type="password"`, `maxLength`, `onSubmit` (Enter), and
/// the size and look a caller gives it with `style`.
#[derive(Clone)]
pub struct InputOptions {
    pub secret: bool,
    /// At most this many characters (typing past it does nothing; a paste is cut there).
    pub max_len: Option<usize>,
    /// Enter in the field, with its value.
    pub on_submit: Option<Rc<dyn Fn(String)>>,
    /// The box's height and the text's size, in logical px.
    pub height: f32,
    pub font: f32,
    /// Space before and after the text.
    pub pad: f32,
    /// Laid over the TextBox's own look (width, background, border, margin…).
    pub style: Option<super::Style>,
}

impl Default for InputOptions {
    fn default() -> Self {
        InputOptions {
            secret: false,
            max_len: None,
            on_submit: None,
            height: 32.0,
            font: INPUT_FONT,
            pad: INPUT_PAD,
            style: None,
        }
    }
}

/// `<Input value placeholder type onChange>`: a one-line text field as Windows 11 draws its
/// TextBox. It takes the keyboard when pressed; typing, the arrows (Ctrl by words, Shift
/// selecting), Home/End, Backspace/Delete, Ctrl+A/C/X/V and the pointer (press, drag, double
/// click) edit it; `on_change` gets every new value. `id` must be unique in the window.
pub fn input(id: &str, value: &str, placeholder: &str, secret: bool, on_change: impl Fn(String) + 'static) -> El {
    input_with(
        id,
        value,
        placeholder,
        InputOptions {
            secret,
            ..InputOptions::default()
        },
        on_change,
    )
}

/// `input` with the rest of `<Input>`'s props (InputOptions).
pub fn input_with(
    id: &str,
    value: &str,
    placeholder: &str,
    opts: InputOptions,
    on_change: impl Fn(String) + 'static,
) -> El {
    let InputOptions {
        secret,
        max_len,
        on_submit,
        height,
        font,
        pad,
        style: extra,
    } = opts;
    // The caret and the selection centred on the box's height.
    let caret_h = (font * 16.0 / INPUT_FONT).round();
    let caret_top = ((height - caret_h) / 2.0 - 1.0).round();
    let line = (height - 2.0) / font;
    let window = super::window::current();
    let on_change: Rc<dyn Fn(String)> = Rc::new(on_change);
    let key = id.to_string();
    // The value given wins, except over an edit of the focused field not rendered yet.
    let st = edit_update(id, |st| {
        if !st.focused {
            st.value = value.to_string();
        }
        let n = st.value.chars().count();
        st.caret = st.caret.min(n);
        st.anchor = st.anchor.map(|a| a.min(n));
    });
    let chars = shown_text(&st.value, secret);
    let xs = boundaries(&chars, font);
    let caret_x = xs[st.caret.min(chars.len())];
    // Keep the caret in view: the text scrolls sideways inside the box.
    let inner = current_rect_of(id).map_or(f32::MAX, |r| (r.w - pad * 2.0 - 2.0).max(1.0));
    let mut scroll_x = st.scroll;
    if caret_x - scroll_x > inner - 1.0 {
        scroll_x = caret_x - inner + 1.0;
    }
    if caret_x < scroll_x {
        scroll_x = caret_x;
    }
    let total = *xs.last().unwrap_or(&0.0);
    scroll_x = scroll_x.min((total - inner + 1.0).max(0.0)).max(0.0);
    if scroll_x != st.scroll {
        edit_update(id, |s| s.scroll = scroll_x);
    }
    let refresh: Rc<dyn Fn()> = Rc::new(move || match &window {
        Some(w) => w.invalidate(),
        None => super::window::invalidate_all(),
    });
    // Commits an edit: the new state, and the value to the owner when it changed.
    let commit = {
        let key = key.clone();
        let refresh = refresh.clone();
        Rc::new(move |mut next: EditState| {
            if let Some(max) = max_len
                && next.value.chars().count() > max
            {
                next.value = next.value.chars().take(max).collect();
                next.caret = next.caret.min(max);
                next.anchor = next.anchor.map(|a| a.min(max));
            }
            let changed = edit_get(&key).value != next.value;
            let value = next.value.clone();
            EDITS.with(|e| e.borrow_mut().insert(key.clone(), next));
            if changed {
                on_change(value);
            }
            refresh();
        })
    };
    let x_in = move |local_x: f32, scroll: f32| local_x - pad - 1.0 + scroll;

    let mut field = pressable()
        .id(id)
        .focusable()
        .s(|s| {
            s.h(height)
                .relative()
                .radius(4)
                .bg("rgba(var(--ink),0.06)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.09)")
                .cursor(Cursor::Text)
                .clip()
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                .focus(StateStyle::new().bg("var(--field)"))
        })
        .on_focus({
            let key = key.clone();
            let refresh = refresh.clone();
            move |on| {
                edit_update(&key, |s| {
                    s.focused = on;
                    if !on {
                        s.anchor = None;
                    }
                });
                refresh();
            }
        })
        .on_pointer_down({
            let key = key.clone();
            let refresh = refresh.clone();
            move |e| {
                let st = edit_get(&key);
                let xs = boundaries(&shown_text(&st.value, secret), font);
                let at = index_at(&xs, x_in(e.local_x, st.scroll));
                let shift = crate::native::win32::key_held(0x10);
                edit_update(&key, |s| {
                    s.anchor = if shift {
                        Some(s.anchor.unwrap_or(s.caret))
                    } else {
                        Some(at)
                    };
                    s.caret = at;
                });
                refresh();
            }
        })
        .on_drag({
            let key = key.clone();
            let refresh = refresh.clone();
            move |e| {
                let st = edit_get(&key);
                let xs = boundaries(&shown_text(&st.value, secret), font);
                let at = index_at(&xs, x_in(e.local_x, st.scroll));
                if at != st.caret {
                    edit_update(&key, |s| s.caret = at);
                    refresh();
                }
            }
        })
        .on_double_click({
            let key = key.clone();
            let refresh = refresh.clone();
            move |_| {
                edit_update(&key, |s| {
                    let chars: Vec<char> = s.value.chars().collect();
                    let c = s.caret.min(chars.len());
                    // The word under the caret (a password field selects all of it).
                    let (a, b) = if secret {
                        (0, chars.len())
                    } else {
                        let mut a = c;
                        while a > 0 && !chars[a - 1].is_whitespace() {
                            a -= 1;
                        }
                        let mut b = c;
                        while b < chars.len() && !chars[b].is_whitespace() {
                            b += 1;
                        }
                        (a, b)
                    };
                    s.anchor = Some(a);
                    s.caret = b;
                });
                refresh();
            }
        })
        .on_key_down({
            let key = key.clone();
            let commit = commit.clone();
            move |k| {
                let mut st = edit_get(&key);
                if k.vk == 0x0D
                    && let Some(submit) = &on_submit
                {
                    submit(st.value.clone());
                    return true;
                }
                // A password is not copied out of its field.
                let copy = |t: &str| {
                    if !secret {
                        set_clipboard_text(t)
                    }
                };
                if !edit_key(&mut st, k, &copy, &clipboard_text) {
                    return false;
                }
                commit(st);
                true
            }
        })
        .on_char({
            let key = key.clone();
            let commit = commit.clone();
            move |c| {
                let mut st = edit_get(&key);
                replace_selection(&mut st, &c.to_string());
                commit(st);
            }
        });
    // The text, moved left by the scroll; the selection under it, the caret over it.
    let mut layer = view().s(|s| s.absolute().top(0).bottom(0).left(pad + 1.0 - scroll_x).w(total + 2.0));
    if st.focused
        && let Some((a, b)) = st.selection()
    {
        let (x0, x1) = (xs[a.min(chars.len())], xs[b.min(chars.len())]);
        layer = layer.child(view().s(|s| {
            s.absolute()
                .left(x0)
                .w((x1 - x0).max(1.0))
                .top(caret_top - 1.0)
                .h(caret_h + 2.0)
                .bg("rgba(10,132,255,0.55)")
        }));
    }
    if chars.is_empty() {
        field = field.child(
            label(placeholder, font, MUTED)
                .s(|s| s.absolute().left(pad + 1.0).top(0).bottom(0).line_height(line).nowrap()),
        );
    } else {
        layer = layer.child(text_el(chars.iter().collect::<String>()).s(|s| {
            s.absolute()
                .left(0)
                .top(0)
                .bottom(0)
                .font_size(font)
                .fg("var(--text)")
                .line_height(line)
                .white_space(WhiteSpace::Pre)
        }));
    }
    if st.focused {
        layer = layer.child(view().s(move |s| {
            s.absolute()
                .left(caret_x)
                .top(caret_top)
                .w(1)
                .h(caret_h)
                .bg("var(--text)")
        }));
        // Windows draws the focused TextBox's bottom edge in the accent colour.
        field = field.child(view().s(|s| s.absolute().left(0).right(0).bottom(0).h(2).bg(ACCENT).z(2)));
    }
    let field = field.child(layer);
    match extra {
        Some(style) => field.style(style),
        None => field,
    }
}

// ---------------------------------------------------------------- Select

/// Whether the drop-down `id` is open.
pub fn select_open(id: &str) -> bool {
    OPEN_SELECT.with(|o| o.borrow().as_deref() == Some(id))
}

fn set_select_open(id: Option<&str>) {
    OPEN_SELECT.with(|o| *o.borrow_mut() = id.map(str::to_string));
    super::window::invalidate_all();
}

/// `<Select value options onValueChange>`: the Windows 11 ComboBox, a box with the chosen label
/// and a chevron; a click opens the list over the window (a portal), where a click picks an
/// option and Esc or a click elsewhere closes it. `id` must be unique in the window.
pub fn select(
    id: &str,
    value: &str,
    options: &[(String, String)],
    width: f32,
    on_change: impl Fn(String) + 'static,
) -> El {
    let chosen = options
        .iter()
        .find(|(v, _)| v == value)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    let open = select_open(id);
    let key = id.to_string();
    let field = pressable()
        .id(id)
        .on_click(move || set_select_open(if select_open(&key) { None } else { Some(&key) }))
        .s(|s| {
            s.w(width)
                .h(32)
                .direction(super::Dir::Row)
                .align(Align::Center)
                .gap(8)
                .padding((0.0, 11.0))
                .radius(4)
                .bg("rgba(var(--ink),0.06)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.09)")
                .cursor(Cursor::Pointer)
                .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                .active(StateStyle::new().bg("rgba(var(--ink),0.04)"))
        })
        .child(label(chosen, INPUT_FONT, "var(--text)").s(|s| s.flex(1).min_w(0).nowrap().ellipsis()))
        .child(label("\u{E70D}", 12, MUTED).s(|s| s.font(FLUENT).line_height(1.0)));
    if !open {
        return field;
    }
    let Some(a) = current_rect_of(id) else {
        return field;
    };
    let (_, win_h) = current_size().unwrap_or((800.0, 600.0));
    let row_h = 36.0;
    let list_h = (options.len() as f32 * row_h + 10.0).min(360.0);
    // Below the box, or above it when the window has no room under it.
    let below = a.y + a.h + 4.0;
    let top = if below + list_h > win_h - 8.0 && a.y - 4.0 - list_h >= 8.0 {
        a.y - 4.0 - list_h
    } else {
        below.min((win_h - 8.0 - list_h).max(8.0))
    };
    let on_change: Rc<dyn Fn(String)> = Rc::new(on_change);
    let rows = options.iter().map(|(v, l)| {
        let on = v == value;
        let pick = v.clone();
        let f = on_change.clone();
        pressable()
            .key(v.clone())
            .id(format!("{id}:{v}"))
            .on_click(move || {
                set_select_open(None);
                f(pick.clone());
            })
            .s(|s| {
                s.h(row_h - 4.0)
                    .shrink(0)
                    .relative()
                    .direction(super::Dir::Row)
                    .align(Align::Center)
                    .padding((0.0, 12.0))
                    .radius(4)
                    .cursor(Cursor::Pointer)
                    .bg(if on { "rgba(var(--ink),0.06)" } else { "rgba(0,0,0,0)" })
                    .hover(StateStyle::new().bg("rgba(var(--ink),0.09)"))
            })
            .child(on.then(|| view().s(|s| s.absolute().left(0).top(9).w(3).h(row_h - 22.0).radius(2).bg(ACCENT))))
            .child(label(l.clone(), INPUT_FONT, "var(--text)").s(|s| s.nowrap().ellipsis().flex(1).min_w(0)))
    });
    let list = scroll()
        .s(|s| {
            s.absolute()
                .left(a.x)
                .top(top)
                .w(a.w)
                .max_h(list_h)
                .padding(4)
                .gap(4)
                .radius(8)
                .bg("var(--surface)")
                .border_width(1)
                .border_color("rgba(var(--ink),0.08)")
                .shadow(shadow(0.0, 6.0, 16.0, "rgba(0,0,0,0.4)"))
                .transition(Prop::Opacity, 120.0, Easing::EaseOut)
        })
        .motion_from(super::MotionValues::new().opacity(0))
        .children(rows);
    portal(
        pressable()
            .on_click(|| set_select_open(None))
            .on_context_menu(|_| set_select_open(None))
            .on_escape(|| set_select_open(None))
            .s(|s| s.absolute().inset(0).radius(0).z(9000).cursor(Cursor::Default))
            .child(list),
    );
    field
}

// ---------------------------------------------------------------- Modal

/// What a `modal` shows (the props of Tarve's `<Modal>`).
pub struct Modal {
    pub title: String,
    pub description: Option<String>,
    pub width: f32,
    pub show_close: bool,
    pub close_on_escape: bool,
    pub close_on_overlay: bool,
    pub background: String,
    pub border_color: String,
    pub on_close: Rc<dyn Fn()>,
}

impl Modal {
    pub fn new(title: &str, on_close: impl Fn() + 'static) -> Modal {
        Modal {
            title: title.to_string(),
            description: None,
            width: 480.0,
            show_close: true,
            close_on_escape: true,
            close_on_overlay: true,
            background: "var(--surface)".into(),
            border_color: "rgba(var(--ink),0.08)".into(),
            on_close: Rc::new(on_close),
        }
    }
}

/// `<Modal open>`: a dialog over the whole window (a portal), the window dimmed behind it: the
/// title, its description and a close button, then `body`, which scrolls when the dialog
/// reaches the window's height. Esc (and, when allowed, a click beside it) closes it.
pub fn modal(m: Modal, body: El) {
    let (_, win_h) = current_size().unwrap_or((800.0, 600.0));
    let close = m.on_close.clone();
    let mut header = row().s(|s| s.align(Align::Start).gap(12).shrink(0)).child(
        super::column()
            .s(|s| s.flex(1).gap(4).min_w(0))
            .child(label(m.title.clone(), 20, "var(--text)").s(|s| s.weight(600)))
            .child(
                m.description
                    .clone()
                    .filter(|d| !d.is_empty())
                    .map(|d| label(d, 13, MUTED)),
            ),
    );
    if m.show_close {
        let close = close.clone();
        header = header.child(
            pressable()
                .on_click(move || close())
                .s(|s| {
                    s.w(32)
                        .h(32)
                        .radius(4)
                        .shrink(0)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .cursor(Cursor::Pointer)
                        .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                })
                .child(label("\u{E8BB}", 10, "var(--text)").s(|s| s.font(FLUENT).line_height(1.0))),
        );
    }
    let dialog = pressable()
        .s(|s| {
            s.w(m.width)
                .max_h(win_h - 64.0)
                .padding(24)
                .gap(16)
                .radius(8)
                .bg(m.background.as_str())
                .border_width(1)
                .border_color(m.border_color.as_str())
                .cursor(Cursor::Default)
                .shadow(shadow(0.0, 8.0, 32.0, "rgba(0,0,0,0.45)"))
                .transition(Prop::Opacity, 140.0, Easing::EaseOut)
                .transition(Prop::Transform, 180.0, Easing::EaseOut)
        })
        .motion_from(super::MotionValues::new().opacity(0).transform(Transform::scale(0.96)))
        .child(header)
        .child(scroll().s(|s| s.shrink(1).min_h(0)).child(body));
    let on_overlay = m.close_on_overlay.then(|| close.clone());
    let mut overlay = pressable()
        .on_click(move || {
            if let Some(f) = &on_overlay {
                f();
            }
        })
        .s(|s| {
            s.absolute()
                .inset(0)
                .radius(0)
                .z(8000)
                .align(Align::Center)
                .justify(Justify::Center)
                .bg("rgba(0,0,0,0.45)")
                .cursor(Cursor::Default)
                .transition(Prop::Opacity, 140.0, Easing::EaseOut)
        })
        .motion_from(super::MotionValues::new().opacity(0))
        .child(dialog);
    if m.close_on_escape {
        overlay = overlay.on_escape(move || close());
    }
    portal(overlay);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u32) -> Key {
        Key { vk, ..Key::default() }
    }

    #[test]
    fn editing_keys() {
        let mut st = EditState {
            value: "hello world".into(),
            caret: 11,
            ..EditState::default()
        };
        let copied = RefCell::new(String::new());
        let copy = |t: &str| *copied.borrow_mut() = t.to_string();
        let paste = || Some("big\nnew".to_string());
        // Ctrl+Backspace takes the last word.
        assert!(edit_key(
            &mut st,
            Key {
                ctrl: true,
                ..key(VK_BACK)
            },
            &copy,
            &paste
        ));
        assert_eq!((st.value.as_str(), st.caret), ("hello ", 6));
        // Shift+Home selects to the start; Ctrl+C copies it.
        edit_key(
            &mut st,
            Key {
                shift: true,
                ..key(VK_HOME)
            },
            &copy,
            &paste,
        );
        assert_eq!(st.selection(), Some((0, 6)));
        edit_key(
            &mut st,
            Key {
                ctrl: true,
                ..key(0x43)
            },
            &copy,
            &paste,
        );
        assert_eq!(copied.borrow().as_str(), "hello ");
        // Pasting replaces the selection, on one line.
        edit_key(
            &mut st,
            Key {
                ctrl: true,
                ..key(0x56)
            },
            &copy,
            &paste,
        );
        assert_eq!((st.value.as_str(), st.caret), ("big new", 7));
        replace_selection(&mut st, "!");
        assert_eq!(st.value, "big new!");
        edit_key(
            &mut st,
            Key {
                ctrl: true,
                ..key(VK_LEFT)
            },
            &copy,
            &paste,
        );
        assert_eq!(st.caret, 4);
        edit_key(&mut st, key(VK_DELETE), &copy, &paste);
        assert_eq!(st.value, "big ew!");
        // Esc and Enter are not the field's.
        assert!(!edit_key(&mut st, key(0x1B), &copy, &paste));
        assert!(!edit_key(&mut st, key(0x0D), &copy, &paste));
    }

    #[test]
    fn caret_hits_the_nearest_boundary() {
        let xs = [0.0, 8.0, 16.0, 30.0];
        assert_eq!(index_at(&xs, 3.0), 0);
        assert_eq!(index_at(&xs, 5.0), 1);
        assert_eq!(index_at(&xs, 24.0), 3);
        assert_eq!(index_at(&xs, 99.0), 3);
    }
}
