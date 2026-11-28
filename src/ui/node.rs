//! The element tree a view function returns, as Tarve's JSX did: `View`, `Row`, `Column`,
//! `Pressable`, `Text`, `Image`, `Svg`. A window re-runs its view function when its state changes
//! and lays out and paints the new tree; per-element state (hover, transitions) is kept by key.

use std::rc::Rc;

use super::image::Pixels;
use super::style::{Align, Dir, MotionValues, Num, Radius, Style};
use super::svg::Svg;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    View,
    Row,
    Column,
    Pressable,
    Text,
    Image,
    Svg,
    /// A box whose content scrolls vertically (Tarve's `<Scroll>`): wheel, scrollbar, clipping.
    Scroll,
}

/// How an image fills its box (`fit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Contain,
    Cover,
    Fill,
}

#[derive(Clone)]
pub enum Content {
    None,
    Text(String),
    Image(Rc<Pixels>, Fit),
    Svg(Rc<Svg>),
}

/// A pointer position in the element's window, in logical px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// `onPointerMove`: the pointer in window coordinates and relative to the element's box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerEvent {
    pub x: f32,
    pub y: f32,
    pub local_x: f32,
    pub local_y: f32,
    /// The element's box size.
    pub width: f32,
    pub height: f32,
}

/// `onDragMove`: the pointer (window coordinates) and the drop target under it (its `id`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DragMove {
    pub x: f32,
    pub y: f32,
    pub over: Option<String>,
}

/// `onDrop`: the dragged element's `id` and where it was released.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DropEvent {
    pub source: String,
    pub x: f32,
    pub y: f32,
}

/// `onFileDrop`: files dropped from the system (Explorer) and where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDrop {
    pub paths: Vec<String>,
    pub x: f32,
    pub y: f32,
}

/// A key pressed while an element has the keyboard focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Key {
    /// The virtual-key code (VK_LEFT, VK_BACK, 'A'…).
    pub vk: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Either Windows key.
    pub win: bool,
}

type Cb<T> = Option<Rc<dyn Fn(T)>>;
type RefCb<T> = Option<Rc<dyn Fn(&T)>>;

#[derive(Clone, Default)]
pub struct Handlers {
    pub click: Option<Rc<dyn Fn()>>,
    pub context_menu: Option<Rc<dyn Fn(Point)>>,
    pub hover: Option<Rc<dyn Fn(bool)>>,
    pub pointer_move: Option<Rc<dyn Fn(PointerEvent)>>,
    pub pointer_leave: Option<Rc<dyn Fn()>>,
    pub pointer_down: Option<Rc<dyn Fn(PointerEvent)>>,
    pub pointer_up: Option<Rc<dyn Fn(PointerEvent)>>,
    pub wheel: Option<Rc<dyn Fn(f32)>>,
    /// Left button pressed on the element, and every move until it is released (anywhere): a
    /// slider's drag.
    pub drag: Option<Rc<dyn Fn(PointerEvent)>>,
    /// Middle button pressed and released on the element.
    pub middle_click: Option<Rc<dyn Fn()>>,
    /// `onSize`: the laid-out width and height, when they change.
    pub size: Option<Rc<dyn Fn(f32, f32)>>,
    /// Double left click on the element (the second press of a pair).
    pub double_click: Cb<PointerEvent>,
    // ---- drag & drop (Tarve's `draggable` / `dropTarget`)
    /// A press past 4 px becomes a drag of this element (a plain click still clicks).
    pub draggable: bool,
    /// Takes other elements of the window dropped on it.
    pub drop_target: bool,
    /// `onDragStart`: where the press began (window coordinates).
    pub drag_start: Cb<Point>,
    pub drag_move: Cb<DragMove>,
    /// `onDragEnd({ cancelled })`: after the drop (or Esc, or the capture lost: cancelled).
    pub drag_end: Cb<bool>,
    /// `onDragEnter(source)`: a dragged element (its `id`) came over this drop target.
    pub drag_enter: RefCb<str>,
    pub drag_leave: Option<Rc<dyn Fn()>>,
    pub drop: Cb<DropEvent>,
    // ---- files from the system (OLE drag & drop)
    pub file_drop_target: bool,
    pub file_drag_enter: RefCb<[String]>,
    pub file_drag_leave: Option<Rc<dyn Fn()>>,
    pub file_drop: Cb<FileDrop>,
    // ---- keyboard
    /// Takes the keyboard focus when pressed.
    pub focusable: bool,
    /// A key while focused; true when handled.
    pub key_down: Option<Rc<dyn Fn(Key) -> bool>>,
    /// A typed character while focused.
    pub char_input: Cb<char>,
    /// The focus came (true) or went (false).
    pub focus: Cb<bool>,
    /// Esc in the window, to the last (topmost) element that has this (a modal, a drop-down).
    pub escape: Option<Rc<dyn Fn()>>,
    /// Moves the window when dragged (a custom title bar), unless a child takes the press.
    pub drag_region: bool,
    /// `onTransitionEnd`: a property's transition reached its target.
    pub transition_end: Cb<super::style::Prop>,
}

impl Handlers {
    pub fn takes_pointer(&self) -> bool {
        self.click.is_some()
            || self.context_menu.is_some()
            || self.hover.is_some()
            || self.pointer_move.is_some()
            || self.pointer_leave.is_some()
            || self.pointer_down.is_some()
            || self.pointer_up.is_some()
            || self.wheel.is_some()
            || self.middle_click.is_some()
            || self.drag.is_some()
            || self.double_click.is_some()
            || self.draggable
            || self.focusable
    }
}

#[derive(Clone)]
pub struct El {
    pub tag: Tag,
    pub style: Style,
    pub content: Content,
    pub children: Vec<El>,
    /// Identity across renders (JSX `key`), for state kept per element.
    pub key: Option<String>,
    /// Lookup name (`id`), e.g. for anchoring popups.
    pub id: Option<String>,
    pub on: Handlers,
    /// The element's compact form (Lines, Meter, Sparkline in a side-edge tile; see widgets::ui).
    pub alt: Option<Box<El>>,
    /// `motionFrom`: values the element starts from when it first appears, moving to its style's
    /// through the style's transitions (an enter animation).
    pub motion_from: Option<Box<MotionValues>>,
}

impl El {
    fn new(tag: Tag, style: Style) -> El {
        El {
            tag,
            style,
            content: Content::None,
            children: Vec::new(),
            key: None,
            id: None,
            on: Handlers::default(),
            alt: None,
            motion_from: None,
        }
    }

    /// Gives the element a compact form, which a compact tile shows instead.
    pub fn compact_alt(mut self, alt: El) -> El {
        self.alt = Some(Box::new(alt));
        self
    }

    /// Adds to the style: `.s(|s| s.gap(6.0).padding(6))`.
    pub fn s(mut self, f: impl FnOnce(Style) -> Style) -> El {
        self.style = f(std::mem::take(&mut self.style));
        self
    }
    /// Replaces the style's set fields with `style`'s.
    pub fn style(mut self, style: Style) -> El {
        self.style = merge(std::mem::take(&mut self.style), style);
        self
    }
    pub fn child(mut self, child: impl Into<Option<El>>) -> El {
        if let Some(child) = child.into() {
            self.children.push(child);
        }
        self
    }
    pub fn children(mut self, children: impl IntoIterator<Item = El>) -> El {
        self.children.extend(children);
        self
    }
    pub fn key(mut self, key: impl Into<String>) -> El {
        self.key = Some(key.into());
        self
    }
    pub fn id(mut self, id: impl Into<String>) -> El {
        self.id = Some(id.into());
        self
    }
    pub fn on_click(mut self, f: impl Fn() + 'static) -> El {
        self.on.click = Some(Rc::new(f));
        self
    }
    pub fn on_context_menu(mut self, f: impl Fn(Point) + 'static) -> El {
        self.on.context_menu = Some(Rc::new(f));
        self
    }
    pub fn on_hover(mut self, f: impl Fn(bool) + 'static) -> El {
        self.on.hover = Some(Rc::new(f));
        self
    }
    pub fn on_pointer_move(mut self, f: impl Fn(PointerEvent) + 'static) -> El {
        self.on.pointer_move = Some(Rc::new(f));
        self
    }
    pub fn on_pointer_leave(mut self, f: impl Fn() + 'static) -> El {
        self.on.pointer_leave = Some(Rc::new(f));
        self
    }
    pub fn on_pointer_down(mut self, f: impl Fn(PointerEvent) + 'static) -> El {
        self.on.pointer_down = Some(Rc::new(f));
        self
    }
    pub fn on_pointer_up(mut self, f: impl Fn(PointerEvent) + 'static) -> El {
        self.on.pointer_up = Some(Rc::new(f));
        self
    }
    pub fn on_wheel(mut self, f: impl Fn(f32) + 'static) -> El {
        self.on.wheel = Some(Rc::new(f));
        self
    }
    pub fn on_drag(mut self, f: impl Fn(PointerEvent) + 'static) -> El {
        self.on.drag = Some(Rc::new(f));
        self
    }
    pub fn on_middle_click(mut self, f: impl Fn() + 'static) -> El {
        self.on.middle_click = Some(Rc::new(f));
        self
    }
    pub fn on_size(mut self, f: impl Fn(f32, f32) + 'static) -> El {
        self.on.size = Some(Rc::new(f));
        self
    }
    pub fn on_double_click(mut self, f: impl Fn(PointerEvent) + 'static) -> El {
        self.on.double_click = Some(Rc::new(f));
        self
    }
    /// `motionFrom`: the values this element enters from.
    pub fn motion_from(mut self, m: MotionValues) -> El {
        self.motion_from = Some(Box::new(m));
        self
    }
    /// `draggable`: a press past 4 px drags this element.
    pub fn draggable(mut self) -> El {
        self.on.draggable = true;
        self
    }
    /// `dropTarget`: other dragged elements may be dropped on this one.
    pub fn drop_target(mut self) -> El {
        self.on.drop_target = true;
        self
    }
    pub fn on_drag_start(mut self, f: impl Fn(Point) + 'static) -> El {
        self.on.drag_start = Some(Rc::new(f));
        self
    }
    pub fn on_drag_move(mut self, f: impl Fn(DragMove) + 'static) -> El {
        self.on.drag_move = Some(Rc::new(f));
        self
    }
    /// `onDragEnd`: `cancelled` when the drag ended without a drop (Esc, capture lost).
    pub fn on_drag_end(mut self, f: impl Fn(bool) + 'static) -> El {
        self.on.drag_end = Some(Rc::new(f));
        self
    }
    pub fn on_drag_enter(mut self, f: impl Fn(&str) + 'static) -> El {
        self.on.drag_enter = Some(Rc::new(f));
        self
    }
    pub fn on_drag_leave(mut self, f: impl Fn() + 'static) -> El {
        self.on.drag_leave = Some(Rc::new(f));
        self
    }
    pub fn on_drop(mut self, f: impl Fn(DropEvent) + 'static) -> El {
        self.on.drop = Some(Rc::new(f));
        self
    }
    /// `onFileDragEnter`: files dragged in from the system came over this element.
    pub fn on_file_drag_enter(mut self, f: impl Fn(&[String]) + 'static) -> El {
        self.on.file_drop_target = true;
        self.on.file_drag_enter = Some(Rc::new(f));
        self
    }
    pub fn on_file_drag_leave(mut self, f: impl Fn() + 'static) -> El {
        self.on.file_drop_target = true;
        self.on.file_drag_leave = Some(Rc::new(f));
        self
    }
    pub fn on_file_drop(mut self, f: impl Fn(FileDrop) + 'static) -> El {
        self.on.file_drop_target = true;
        self.on.file_drop = Some(Rc::new(f));
        self
    }
    /// Takes the keyboard focus when pressed (`focusable`).
    pub fn focusable(mut self) -> El {
        self.on.focusable = true;
        self
    }
    pub fn on_key_down(mut self, f: impl Fn(Key) -> bool + 'static) -> El {
        self.on.key_down = Some(Rc::new(f));
        self
    }
    pub fn on_char(mut self, f: impl Fn(char) + 'static) -> El {
        self.on.char_input = Some(Rc::new(f));
        self
    }
    pub fn on_focus(mut self, f: impl Fn(bool) + 'static) -> El {
        self.on.focus = Some(Rc::new(f));
        self
    }
    /// `onEscape`: Esc anywhere in the window, given to the topmost element that has it.
    pub fn on_escape(mut self, f: impl Fn() + 'static) -> El {
        self.on.escape = Some(Rc::new(f));
        self
    }
    /// `onTransitionEnd({ property })`: a transition of this element reached its target.
    pub fn on_transition_end(mut self, f: impl Fn(super::style::Prop) + 'static) -> El {
        self.on.transition_end = Some(Rc::new(f));
        self
    }
    /// A window drag region (custom title bar): dragging it moves the window.
    pub fn drag_region(mut self) -> El {
        self.on.drag_region = true;
        self
    }
}

/// `b`'s set fields over `a`'s.
pub fn merge(a: Style, b: Style) -> Style {
    macro_rules! pick {
        ($($f:ident),*) => { Style { $($f: b.$f.or(a.$f),)* transition: if b.transition.is_empty() { a.transition } else { b.transition } } };
    }
    pick!(
        width,
        height,
        min_width,
        min_height,
        max_width,
        max_height,
        flex,
        grow,
        shrink,
        basis,
        position,
        top,
        right,
        bottom,
        left,
        direction,
        wrap,
        gap,
        row_gap,
        column_gap,
        padding,
        margin,
        align,
        justify,
        align_self,
        hidden,
        clip,
        z_index,
        border_width,
        aspect_ratio,
        background,
        gradient,
        foreground,
        border_color,
        radius,
        opacity,
        transform,
        box_shadow,
        font_size,
        font_weight,
        font_family,
        italic,
        strike,
        line_height,
        letter_spacing,
        text_align,
        white_space,
        ellipsis,
        text_transform,
        tabular_nums,
        cursor,
        pointer_none,
        hover,
        active,
        focus,
        group,
        group_hover,
        animation
    )
}

/// `<View>`: a box; children in a column (Tarve's default direction).
pub fn view() -> El {
    El::new(Tag::View, Style::default())
}

/// `<Row>`: children side by side, centred across.
pub fn row() -> El {
    El::new(
        Tag::Row,
        Style {
            direction: Some(Dir::Row),
            align: Some(Align::Center),
            ..Style::default()
        },
    )
}

/// `<Column>`: children stacked.
pub fn column() -> El {
    El::new(
        Tag::Column,
        Style {
            direction: Some(Dir::Column),
            ..Style::default()
        },
    )
}

/// `<Pressable>`: a box that takes clicks (theme radius sm = 6, as Tarve's).
pub fn pressable() -> El {
    El::new(
        Tag::Pressable,
        Style {
            radius: Some(Radius::from(6.0)),
            ..Style::default()
        },
    )
}

/// `<Text size color weight>`: inherited font settings unless given.
pub fn text(content: impl Into<String>) -> El {
    let mut el = El::new(Tag::Text, Style::default());
    el.content = Content::Text(content.into());
    el
}

/// `<Text size={size} color={color}>` in one call.
pub fn label(content: impl Into<String>, size: impl Num, color: &str) -> El {
    text(content).s(|s| s.font_size(size).fg(color))
}

/// `<Scroll>`: a column whose content scrolls vertically when taller than the box.
pub fn scroll() -> El {
    El::new(
        Tag::Scroll,
        Style {
            direction: Some(Dir::Column),
            clip: Some(true),
            ..Style::default()
        },
    )
}

/// `<Image src width height fit>`.
pub fn image(pixels: Rc<Pixels>, width: impl Num, height: impl Num, fit: Fit) -> El {
    let mut el = El::new(Tag::Image, Style::new().w(width.f()).h(height.f()));
    el.content = Content::Image(pixels, fit);
    el
}

/// `<Svg width height viewBox>` with its shapes.
pub fn svg(svg: Svg, width: impl Num, height: impl Num) -> El {
    svg_shared(Rc::new(svg), width, height)
}

/// `svg`, with shapes kept elsewhere (a drawing built once and shown on many frames).
pub fn svg_shared(svg: Rc<Svg>, width: impl Num, height: impl Num) -> El {
    let mut el = El::new(Tag::Svg, Style::new().w(width.f()).h(height.f()));
    el.content = Content::Svg(svg);
    el
}

impl El {
    /// The text of a `Text` element.
    pub fn text_content(&self) -> Option<&str> {
        match &self.content {
            Content::Text(t) => Some(t),
            _ => None,
        }
    }
}
