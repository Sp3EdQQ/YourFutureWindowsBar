//! Tarve's `Style` (packages/protocol), the subset windows-bar uses, as a Rust builder:
//! `Style::new().w(52).h(52).radius(12).bg("#1c1c1f")`. Every field is optional; unset fields take
//! Tarve's defaults (column, stretch, start, shrink 1, border-box) when laid out.

use super::color::{Color, IntoColor};

/// A CSS length: px, %, or auto.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Pct(f32),
    Auto,
}

impl From<f32> for Length {
    fn from(v: f32) -> Self {
        Length::Px(v)
    }
}
impl From<f64> for Length {
    fn from(v: f64) -> Self {
        Length::Px(v as f32)
    }
}
impl From<u32> for Length {
    fn from(v: u32) -> Self {
        Length::Px(v as f32)
    }
}
impl From<i32> for Length {
    fn from(v: i32) -> Self {
        Length::Px(v as f32)
    }
}

/// A number a setter takes: f32, f64 (the theme's values) or an integer.
pub trait Num: Copy {
    fn f(self) -> f32;
}
impl Num for f32 {
    fn f(self) -> f32 {
        self
    }
}
impl Num for f64 {
    fn f(self) -> f32 {
        self as f32
    }
}
impl Num for i32 {
    fn f(self) -> f32 {
        self as f32
    }
}
impl Num for u32 {
    fn f(self) -> f32 {
        self as f32
    }
}

/// `"50%"` as a length.
pub fn pct(v: f32) -> Length {
    Length::Pct(v)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
    Baseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
    Around,
    Evenly,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    NoWrap,
    Pre,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Upper,
    Lower,
    Capitalize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Auto,
    None,
    Default,
    Pointer,
    Text,
    Move,
    Grab,
    Grabbing,
    NotAllowed,
    EwResize,
    NsResize,
    Crosshair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Easing {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    Spring,
}

/// Per-side values; `None` sides keep 0 (padding, border) or auto-less 0 (margin).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sides {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
}

impl Sides {
    pub fn all(v: f32) -> Sides {
        Sides {
            top: Some(v),
            right: Some(v),
            bottom: Some(v),
            left: Some(v),
        }
    }
    /// `{ top, right, bottom, left }` with 0 for unset sides.
    pub fn resolved(&self) -> [f32; 4] {
        [
            self.top.unwrap_or(0.0),
            self.right.unwrap_or(0.0),
            self.bottom.unwrap_or(0.0),
            self.left.unwrap_or(0.0),
        ]
    }
    pub fn x(v: f32) -> Sides {
        Sides {
            left: Some(v),
            right: Some(v),
            ..Default::default()
        }
    }
    pub fn y(v: f32) -> Sides {
        Sides {
            top: Some(v),
            bottom: Some(v),
            ..Default::default()
        }
    }
    pub fn top(mut self, v: f32) -> Sides {
        self.top = Some(v);
        self
    }
    pub fn right(mut self, v: f32) -> Sides {
        self.right = Some(v);
        self
    }
    pub fn bottom(mut self, v: f32) -> Sides {
        self.bottom = Some(v);
        self
    }
    pub fn left(mut self, v: f32) -> Sides {
        self.left = Some(v);
        self
    }
}

/// CSS shorthand: (vertical, horizontal).
impl From<(f32, f32)> for Sides {
    fn from((y, x): (f32, f32)) -> Self {
        Sides {
            top: Some(y),
            right: Some(x),
            bottom: Some(y),
            left: Some(x),
        }
    }
}
/// CSS shorthand: (top, right, bottom, left).
impl From<(f32, f32, f32, f32)> for Sides {
    fn from((top, right, bottom, left): (f32, f32, f32, f32)) -> Self {
        Sides {
            top: Some(top),
            right: Some(right),
            bottom: Some(bottom),
            left: Some(left),
        }
    }
}
impl From<f32> for Sides {
    fn from(v: f32) -> Self {
        Sides::all(v)
    }
}
impl From<f64> for Sides {
    fn from(v: f64) -> Self {
        Sides::all(v as f32)
    }
}
impl From<i32> for Sides {
    fn from(v: i32) -> Self {
        Sides::all(v as f32)
    }
}
/// `[vertical, horizontal]`, as CSS's two-value shorthand.
impl From<[f32; 2]> for Sides {
    fn from([v, h]: [f32; 2]) -> Self {
        Sides {
            top: Some(v),
            right: Some(h),
            bottom: Some(v),
            left: Some(h),
        }
    }
}
/// `[top, right, bottom, left]`.
impl From<[f32; 4]> for Sides {
    fn from([t, r, b, l]: [f32; 4]) -> Self {
        Sides {
            top: Some(t),
            right: Some(r),
            bottom: Some(b),
            left: Some(l),
        }
    }
}

/// Corner radii: top-left, top-right, bottom-right, bottom-left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Radius(pub [f32; 4]);

impl Radius {
    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|r| *r <= 0.0)
    }
    pub fn uniform(&self) -> Option<f32> {
        let r = self.0[0];
        self.0.iter().all(|v| (*v - r).abs() < 0.01).then_some(r)
    }
}
impl From<f32> for Radius {
    fn from(v: f32) -> Self {
        Radius([v; 4])
    }
}
impl From<f64> for Radius {
    fn from(v: f64) -> Self {
        Radius([v as f32; 4])
    }
}
impl From<i32> for Radius {
    fn from(v: i32) -> Self {
        Radius([v as f32; 4])
    }
}
impl From<[f32; 4]> for Radius {
    fn from(v: [f32; 4]) -> Self {
        Radius(v)
    }
}

/// CSS `transform` restricted to what Tarve supports: translate and scale, about the box centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub x: f32,
    pub y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        x: 0.0,
        y: 0.0,
        scale_x: 1.0,
        scale_y: 1.0,
    };

    pub fn scale(s: f32) -> Transform {
        Transform {
            scale_x: s,
            scale_y: s,
            ..Transform::IDENTITY
        }
    }
    pub fn translate(x: f32, y: f32) -> Transform {
        Transform {
            x,
            y,
            ..Transform::IDENTITY
        }
    }
    pub fn is_identity(&self) -> bool {
        *self == Transform::IDENTITY
    }
    pub fn lerp(a: Transform, b: Transform, t: f32) -> Transform {
        let m = |p: f32, q: f32| p + (q - p) * t;
        Transform {
            x: m(a.x, b.x),
            y: m(a.y, b.y),
            scale_x: m(a.scale_x, b.scale_x),
            scale_y: m(a.scale_y, b.scale_y),
        }
    }

    /// CSS syntax: `"scale(1.12)"`, `"translateY(-2px) scale(1.02)"`, `"translate(4px, 2px)"`.
    pub fn parse(text: &str) -> Option<Transform> {
        let mut t = Transform::IDENTITY;
        for part in text.split(')').map(str::trim).filter(|p| !p.is_empty()) {
            let (name, args) = part.split_once('(')?;
            let nums: Vec<f32> = args
                .split([',', ' '])
                .filter(|a| !a.is_empty())
                .map(|a| crate::util::js_parse_float(a) as f32)
                .collect();
            let first = *nums.first()?;
            match name.trim() {
                "scale" => {
                    t.scale_x *= first;
                    t.scale_y *= nums.get(1).copied().unwrap_or(first);
                }
                "scaleX" => t.scale_x *= first,
                "scaleY" => t.scale_y *= first,
                "translate" => {
                    t.x += first;
                    t.y += nums.get(1).copied().unwrap_or(0.0);
                }
                "translateX" => t.x += first,
                "translateY" => t.y += first,
                _ => return None,
            }
        }
        Some(t)
    }
}

/// A box shadow (`boxShadow`): offset, blur, spread, colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

/// A CSS `linear-gradient`: its angle (0 = to top, 90 = to right) and colour stops (position 0-1,
/// or None to spread evenly between the neighbours).
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub angle: f32,
    pub stops: Vec<(Color, Option<f32>)>,
}

impl Gradient {
    /// `linear-gradient(160deg, #3a3a40, #1b1b1f)`, `linear-gradient(to bottom, c 0%, c 60%, d 100%)`.
    pub fn parse(css: &str) -> Option<Gradient> {
        let inner = css.trim().strip_prefix("linear-gradient(")?.strip_suffix(')')?;
        // Split on commas outside parentheses (rgba(...) holds commas).
        let mut parts = Vec::new();
        let (mut depth, mut start) = (0, 0);
        for (i, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(inner[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        parts.push(inner[start..].trim());
        let mut angle = 180.0;
        let first = parts[0];
        let stops_from = if let Some(deg) = first.strip_suffix("deg") {
            angle = deg.trim().parse().ok()?;
            1
        } else if let Some(dir) = first.strip_prefix("to ") {
            angle = match dir.trim() {
                "top" => 0.0,
                "right" => 90.0,
                "bottom" => 180.0,
                "left" => 270.0,
                "bottom right" | "right bottom" => 135.0,
                "top right" | "right top" => 45.0,
                "bottom left" | "left bottom" => 225.0,
                "top left" | "left top" => 315.0,
                _ => return None,
            };
            1
        } else {
            0
        };
        let mut stops = Vec::new();
        for p in &parts[stops_from..] {
            // "color [pos%]": the position is the last token when it ends in %.
            let (color, pos) = match p.rsplit_once(' ') {
                Some((c, pos)) if pos.ends_with('%') => (
                    c.trim(),
                    pos.trim_end_matches('%').parse::<f32>().ok().map(|v| v / 100.0),
                ),
                _ => (p.trim(), None),
            };
            stops.push((Color::parse(color)?, pos));
        }
        (stops.len() >= 2).then_some(Gradient { angle, stops })
    }

    /// Stops with every position filled in (CSS: first 0, last 1, the rest spread evenly).
    pub fn resolved(&self) -> Vec<(Color, f32)> {
        let n = self.stops.len();
        let mut pos: Vec<Option<f32>> = self.stops.iter().map(|s| s.1).collect();
        if pos[0].is_none() {
            pos[0] = Some(0.0);
        }
        if pos[n - 1].is_none() {
            pos[n - 1] = Some(1.0);
        }
        let mut i = 1;
        while i < n {
            if pos[i].is_none() {
                let start = i - 1;
                let mut end = i;
                while pos[end].is_none() {
                    end += 1;
                }
                let (a, b) = (pos[start].unwrap_or(0.0), pos[end].unwrap_or(1.0));
                for (k, slot) in pos.iter_mut().enumerate().take(end).skip(i) {
                    *slot = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
                }
                i = end;
            }
            i += 1;
        }
        self.stops
            .iter()
            .zip(pos)
            .map(|((c, _), p)| (*c, p.unwrap_or(0.0)))
            .collect()
    }
}

/// One property's transition (`transition: { width: { duration: 180, easing: "easeOut" } }`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transition {
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
}

impl Transition {
    pub fn new(duration: f32, easing: Easing) -> Transition {
        Transition {
            duration,
            delay: 0.0,
            easing,
        }
    }
}

/// The animatable properties (Tarve's MotionProperty).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Prop {
    All,
    Width,
    Height,
    Top,
    Right,
    Bottom,
    Left,
    Opacity,
    Radius,
    Background,
    Foreground,
    BorderColor,
    Transform,
    BoxShadow,
}

/// `motionFrom` values (Tarve's `MotionValues`): where an element's numbers and transform start
/// when it first appears.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MotionValues {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    pub opacity: Option<f32>,
    pub transform: Option<Transform>,
}

impl MotionValues {
    pub fn new() -> MotionValues {
        MotionValues::default()
    }
    pub fn opacity(mut self, v: impl Num) -> Self {
        self.opacity = Some(v.f());
        self
    }
    pub fn width(mut self, v: impl Num) -> Self {
        self.width = Some(v.f());
        self
    }
    pub fn height(mut self, v: impl Num) -> Self {
        self.height = Some(v.f());
        self
    }
    pub fn top(mut self, v: impl Num) -> Self {
        self.top = Some(v.f());
        self
    }
    pub fn left(mut self, v: impl Num) -> Self {
        self.left = Some(v.f());
        self
    }
    pub fn transform(mut self, t: Transform) -> Self {
        self.transform = Some(t);
        self
    }

    /// The start value for a layout property.
    pub fn of(&self, prop: Prop) -> Option<f32> {
        match prop {
            Prop::Width => self.width,
            Prop::Height => self.height,
            Prop::Top => self.top,
            Prop::Right => self.right,
            Prop::Bottom => self.bottom,
            Prop::Left => self.left,
            Prop::Opacity => self.opacity,
            _ => None,
        }
    }
}

/// CSS `animation` over two keyframes (Tarve's `StyleAnimation`): `from` names the animated
/// properties, `to` defaults to the style's own value for each; `iterations` may be infinite;
/// `alternate` plays every other run backwards. A changed animation starts over, an unchanged one
/// runs on through re-renders, removing it stops it.
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub from: StateStyle,
    pub to: Option<StateStyle>,
    /// One run, in ms.
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
    /// Runs (`f32::INFINITY`: for ever).
    pub iterations: f32,
    pub alternate: bool,
}

impl Animation {
    /// One run of `duration` ms from `from` to the style's own values, with Tarve's defaults
    /// (ease, once, normal direction).
    pub fn new(from: StateStyle, duration: f32) -> Animation {
        Animation {
            from,
            to: None,
            duration,
            delay: 0.0,
            easing: Easing::Ease,
            iterations: 1.0,
            alternate: false,
        }
    }
    pub fn to(mut self, to: StateStyle) -> Self {
        self.to = Some(to);
        self
    }
    pub fn easing(mut self, e: Easing) -> Self {
        self.easing = e;
        self
    }
    pub fn iterations(mut self, n: f32) -> Self {
        self.iterations = n;
        self
    }
    pub fn infinite(mut self) -> Self {
        self.iterations = f32::INFINITY;
        self
    }
    pub fn alternate(mut self) -> Self {
        self.alternate = true;
        self
    }
    pub fn delay(mut self, ms: f32) -> Self {
        self.delay = ms;
        self
    }
}

/// Visual properties a state (hover, active, groupHover) may override.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StateStyle {
    pub background: Option<Color>,
    pub foreground: Option<Color>,
    pub border_color: Option<Color>,
    pub opacity: Option<f32>,
    pub transform: Option<Transform>,
    pub box_shadow: Option<Vec<Shadow>>,
}

impl StateStyle {
    pub fn new() -> StateStyle {
        StateStyle::default()
    }
    pub fn bg(mut self, c: impl IntoColor) -> Self {
        self.background = c.into_color();
        self
    }
    pub fn fg(mut self, c: impl IntoColor) -> Self {
        self.foreground = c.into_color();
        self
    }
    pub fn border_color(mut self, c: impl IntoColor) -> Self {
        self.border_color = c.into_color();
        self
    }
    pub fn opacity(mut self, v: impl Num) -> Self {
        self.opacity = Some(v.f());
        self
    }
    pub fn transform(mut self, t: Transform) -> Self {
        self.transform = Some(t);
        self
    }
    pub fn transform_css(mut self, css: &str) -> Self {
        self.transform = Transform::parse(css);
        self
    }
    pub fn shadow(mut self, s: Shadow) -> Self {
        self.box_shadow.get_or_insert_with(Vec::new).push(s);
        self
    }

    /// Overlays `other`'s set fields on this one.
    pub fn merge(&mut self, other: &StateStyle) {
        if other.background.is_some() {
            self.background = other.background;
        }
        if other.foreground.is_some() {
            self.foreground = other.foreground;
        }
        if other.border_color.is_some() {
            self.border_color = other.border_color;
        }
        if other.opacity.is_some() {
            self.opacity = other.opacity;
        }
        if other.transform.is_some() {
            self.transform = other.transform;
        }
        if other.box_shadow.is_some() {
            self.box_shadow.clone_from(&other.box_shadow);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    // ---- box
    pub width: Option<Length>,
    pub height: Option<Length>,
    pub min_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_width: Option<Length>,
    pub max_height: Option<Length>,
    /// `flex: N` = grow N, shrink 1, basis 0.
    pub flex: Option<f32>,
    pub grow: Option<f32>,
    pub shrink: Option<f32>,
    pub basis: Option<Length>,
    pub position: Option<Position>,
    pub top: Option<Length>,
    pub right: Option<Length>,
    pub bottom: Option<Length>,
    pub left: Option<Length>,
    pub direction: Option<Dir>,
    pub wrap: Option<bool>,
    pub gap: Option<f32>,
    pub row_gap: Option<f32>,
    pub column_gap: Option<f32>,
    pub padding: Option<Sides>,
    pub margin: Option<Sides>,
    pub align: Option<Align>,
    pub justify: Option<Justify>,
    pub align_self: Option<Align>,
    /// `display: "none"`.
    pub hidden: Option<bool>,
    /// `overflow: "hidden"`: clips children, lets the box shrink below its content.
    pub clip: Option<bool>,
    pub z_index: Option<i32>,
    pub border_width: Option<Sides>,
    pub aspect_ratio: Option<f32>,
    // ---- paint (also in states)
    pub background: Option<Color>,
    /// A CSS linear-gradient background (drawn when `background` is unset).
    pub gradient: Option<Gradient>,
    pub foreground: Option<Color>,
    pub border_color: Option<Color>,
    pub radius: Option<Radius>,
    pub opacity: Option<f32>,
    pub transform: Option<Transform>,
    pub box_shadow: Option<Vec<Shadow>>,
    // ---- text (inherited)
    pub font_size: Option<f32>,
    pub font_weight: Option<u16>,
    pub font_family: Option<String>,
    pub italic: Option<bool>,
    /// A line through the text (CSS `text-decoration: line-through`).
    pub strike: Option<bool>,
    pub line_height: Option<f32>,
    pub letter_spacing: Option<f32>,
    pub text_align: Option<TextAlign>,
    pub white_space: Option<WhiteSpace>,
    pub ellipsis: Option<bool>,
    pub text_transform: Option<TextTransform>,
    pub tabular_nums: Option<bool>,
    // ---- interaction
    pub cursor: Option<Cursor>,
    /// `pointerEvents: "none"` (inherited; `Some(false)` takes the pointer again).
    pub pointer_none: Option<bool>,
    pub hover: Option<Box<StateStyle>>,
    pub active: Option<Box<StateStyle>>,
    /// While the element has the keyboard focus.
    pub focus: Option<Box<StateStyle>>,
    pub group: Option<bool>,
    pub group_hover: Option<Box<StateStyle>>,
    pub transition: Vec<(Prop, Transition)>,
    /// CSS `animation` keyframes (paint properties: opacity, transform, colours).
    pub animation: Option<Box<Animation>>,
}

macro_rules! setter {
    ($($(#[$m:meta])* $fn:ident => $field:ident : $ty:ty),* $(,)?) => {
        $( $(#[$m])* pub fn $fn(mut self, v: impl Into<$ty>) -> Self { self.$field = Some(v.into()); self } )*
    };
}

macro_rules! color_setter {
    ($($fn:ident => $field:ident),* $(,)?) => {
        $( pub fn $fn(mut self, c: impl IntoColor) -> Self { self.$field = c.into_color(); self } )*
    };
}

impl Style {
    pub fn new() -> Style {
        Style::default()
    }

    setter! {
        w => width: Length,
        h => height: Length,
        min_w => min_width: Length,
        min_h => min_height: Length,
        max_w => max_width: Length,
        max_h => max_height: Length,
        basis => basis: Length,
        top => top: Length,
        right => right: Length,
        bottom => bottom: Length,
        left => left: Length,
        padding => padding: Sides,
        margin => margin: Sides,
        border_width => border_width: Sides,
        radius => radius: Radius,
    }

    color_setter! { bg => background, fg => foreground, border_color => border_color }

    /// A CSS background: a colour or a `linear-gradient(...)`.
    pub fn bg_css(mut self, css: &str) -> Self {
        if css.trim_start().starts_with("linear-gradient(") {
            self.gradient = Gradient::parse(css);
            self.background = None;
        } else {
            self.background = css.into_color();
            self.gradient = None;
        }
        self
    }

    /// Width and height at once.
    pub fn size(self, w: impl Into<Length> + Copy, h: impl Into<Length>) -> Self {
        self.w(w).h(h)
    }
    pub fn flex(mut self, grow: impl Num) -> Self {
        self.flex = Some(grow.f());
        self
    }
    pub fn grow(mut self, v: impl Num) -> Self {
        self.grow = Some(v.f());
        self
    }
    pub fn shrink(mut self, v: impl Num) -> Self {
        self.shrink = Some(v.f());
        self
    }
    pub fn absolute(mut self) -> Self {
        self.position = Some(Position::Absolute);
        self
    }
    pub fn relative(mut self) -> Self {
        self.position = Some(Position::Relative);
        self
    }
    /// top, right, bottom and left at once (`inset: 0`).
    pub fn inset(self, v: impl Num) -> Self {
        let v = v.f();
        self.top(v).right(v).bottom(v).left(v)
    }
    pub fn direction(mut self, d: Dir) -> Self {
        self.direction = Some(d);
        self
    }
    pub fn row(self) -> Self {
        self.direction(Dir::Row)
    }
    pub fn column(self) -> Self {
        self.direction(Dir::Column)
    }
    pub fn wrap(mut self, on: bool) -> Self {
        self.wrap = Some(on);
        self
    }
    pub fn gap(mut self, v: impl Num) -> Self {
        self.gap = Some(v.f());
        self
    }
    pub fn row_gap(mut self, v: impl Num) -> Self {
        self.row_gap = Some(v.f());
        self
    }
    pub fn column_gap(mut self, v: impl Num) -> Self {
        self.column_gap = Some(v.f());
        self
    }
    pub fn align(mut self, a: Align) -> Self {
        self.align = Some(a);
        self
    }
    pub fn justify(mut self, j: Justify) -> Self {
        self.justify = Some(j);
        self
    }
    pub fn align_self(mut self, a: Align) -> Self {
        self.align_self = Some(a);
        self
    }
    /// `display: "none"` when `on`.
    pub fn hidden(mut self, on: bool) -> Self {
        self.hidden = Some(on);
        self
    }
    /// `overflow: "hidden"`.
    pub fn clip(mut self) -> Self {
        self.clip = Some(true);
        self
    }
    pub fn z(mut self, z: i32) -> Self {
        self.z_index = Some(z);
        self
    }
    pub fn aspect(mut self, ratio: impl Num) -> Self {
        self.aspect_ratio = Some(ratio.f());
        self
    }
    pub fn opacity(mut self, v: impl Num) -> Self {
        self.opacity = Some(v.f());
        self
    }
    pub fn transform(mut self, t: Transform) -> Self {
        self.transform = Some(t);
        self
    }
    /// CSS transform text (`"scale(0.97)"`).
    pub fn transform_css(mut self, css: &str) -> Self {
        self.transform = Transform::parse(css);
        self
    }
    pub fn shadow(mut self, s: Shadow) -> Self {
        self.box_shadow.get_or_insert_with(Vec::new).push(s);
        self
    }
    pub fn font_size(mut self, v: impl Num) -> Self {
        self.font_size = Some(v.f());
        self
    }
    pub fn weight(mut self, v: u16) -> Self {
        self.font_weight = Some(v);
        self
    }
    pub fn font(mut self, family: &str) -> Self {
        self.font_family = Some(family.to_string());
        self
    }
    pub fn italic(mut self) -> Self {
        self.italic = Some(true);
        self
    }
    /// `text-decoration: line-through` (inherited, like the other text settings).
    pub fn strike(mut self, on: bool) -> Self {
        self.strike = Some(on);
        self
    }
    pub fn line_height(mut self, v: impl Num) -> Self {
        self.line_height = Some(v.f());
        self
    }
    pub fn letter_spacing(mut self, v: impl Num) -> Self {
        self.letter_spacing = Some(v.f());
        self
    }
    pub fn text_align(mut self, a: TextAlign) -> Self {
        self.text_align = Some(a);
        self
    }
    /// `whiteSpace: "nowrap"`.
    pub fn nowrap(mut self) -> Self {
        self.white_space = Some(WhiteSpace::NoWrap);
        self
    }
    pub fn white_space(mut self, w: WhiteSpace) -> Self {
        self.white_space = Some(w);
        self
    }
    /// `textOverflow: "ellipsis"`.
    pub fn ellipsis(mut self) -> Self {
        self.ellipsis = Some(true);
        self
    }
    pub fn text_transform(mut self, t: TextTransform) -> Self {
        self.text_transform = Some(t);
        self
    }
    /// `fontVariantNumeric: "tabular-nums"` (the original's `numeric`).
    pub fn tabular(mut self) -> Self {
        self.tabular_nums = Some(true);
        self
    }
    pub fn cursor(mut self, c: Cursor) -> Self {
        self.cursor = Some(c);
        self
    }
    /// `pointerEvents: "none"`.
    pub fn pointer_none(mut self) -> Self {
        self.pointer_none = Some(true);
        self
    }
    /// `pointerEvents: "auto"`: takes the pointer again under a `pointer_none` parent.
    pub fn pointer_auto(mut self) -> Self {
        self.pointer_none = Some(false);
        self
    }
    pub fn hover(mut self, s: StateStyle) -> Self {
        self.hover = Some(Box::new(s));
        self
    }
    pub fn active(mut self, s: StateStyle) -> Self {
        self.active = Some(Box::new(s));
        self
    }
    pub fn group(mut self) -> Self {
        self.group = Some(true);
        self
    }
    pub fn focus(mut self, s: StateStyle) -> Self {
        self.focus = Some(Box::new(s));
        self
    }
    /// CSS `animation` (`None` stops it).
    pub fn animation(mut self, a: Option<Animation>) -> Self {
        self.animation = a.map(Box::new);
        self
    }
    pub fn group_hover(mut self, s: StateStyle) -> Self {
        self.group_hover = Some(Box::new(s));
        self
    }
    /// `transition: { [prop]: { duration, easing } }`; repeat for more properties.
    pub fn transition(mut self, prop: Prop, duration: f32, easing: Easing) -> Self {
        self.transition.retain(|(p, _)| *p != prop);
        self.transition.push((prop, Transition::new(duration, easing)));
        self
    }

    /// `transition` with a delay (ms) before it starts.
    pub fn transition_with(mut self, prop: Prop, duration: f32, delay: f32, easing: Easing) -> Self {
        self.transition.retain(|(p, _)| *p != prop);
        self.transition.push((
            prop,
            Transition {
                duration,
                delay,
                easing,
            },
        ));
        self
    }

    /// The transition for `prop`, falling back to `all`.
    pub fn transition_for(&self, prop: Prop) -> Option<Transition> {
        self.transition
            .iter()
            .find(|(p, _)| *p == prop)
            .or_else(|| self.transition.iter().find(|(p, _)| *p == Prop::All))
            .map(|(_, t)| *t)
    }

    /// The paint fields of this style with `state` laid over them.
    pub fn paint_with(&self, state: Option<&StateStyle>) -> StateStyle {
        let mut s = StateStyle {
            background: self.background,
            foreground: self.foreground,
            border_color: self.border_color,
            opacity: self.opacity,
            transform: self.transform,
            box_shadow: self.box_shadow.clone(),
        };
        if let Some(state) = state {
            s.merge(state);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_from_css() {
        assert_eq!(Transform::parse("scale(1.12)"), Some(Transform::scale(1.12)));
        let t = Transform::parse("translateY(-2px) scale(1.02)").unwrap();
        assert_eq!((t.y, t.scale_x), (-2.0, 1.02));
        assert_eq!(Transform::parse("rotate(4deg)"), None);
    }

    #[test]
    fn builder_and_transitions() {
        let s = Style::new()
            .w(52)
            .padding([0.0, 10.0])
            .bg("#1c1c1f")
            .transition(Prop::Width, 180.0, Easing::EaseOut)
            .transition(Prop::All, 120.0, Easing::Linear);
        assert_eq!(s.width, Some(Length::Px(52.0)));
        assert_eq!(s.padding.unwrap().resolved(), [0.0, 10.0, 0.0, 10.0]);
        assert_eq!(s.transition_for(Prop::Width).unwrap().duration, 180.0);
        assert_eq!(s.transition_for(Prop::Opacity).unwrap().duration, 120.0);
    }
}

#[cfg(test)]
mod gradient_tests {
    use super::*;

    #[test]
    fn parses_css_gradients() {
        let g = Gradient::parse("linear-gradient(160deg, #3a3a40, #1b1b1f)").unwrap();
        assert_eq!(g.angle, 160.0);
        assert_eq!(g.resolved().iter().map(|s| s.1).collect::<Vec<_>>(), vec![0.0, 1.0]);
        let g = Gradient::parse("linear-gradient(to bottom, rgba(1,2,3,1) 0%, rgba(1,2,3,1) 60%, rgba(1,2,3,0) 100%)")
            .unwrap();
        assert_eq!(g.angle, 180.0);
        assert_eq!(g.resolved()[1].1, 0.6);
        let g = Gradient::parse("linear-gradient(90deg, red, white, blue, black)").unwrap();
        let p: Vec<f32> = g.resolved().iter().map(|s| s.1).collect();
        assert!((p[1] - 1.0 / 3.0).abs() < 1e-6 && (p[2] - 2.0 / 3.0).abs() < 1e-6);
    }
}
