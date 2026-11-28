//! Element tree → flat frame with absolute boxes, laid out by Taffy (0.14, the version Tarve
//! pins) with Tarve's style mapping (native/src/tree/css_layout.rs): column by default, `align`
//! stretch, `justify` start, shrink 1, border-box sizing, `flex: N` = N 1 0, `overflow: hidden`
//! lets a box shrink below its content, images and SVGs never shrink below their size.
//! Font settings, colour, cursor and pointer-events inherit down the tree, as CSS does.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use taffy::prelude::*;
use taffy::{AvailableSpace, BoxSizing, Overflow, Point as TPoint};

use super::color::Color;
use super::node::{Content, El, Handlers, Tag};
use super::style::{Align, Cursor, Dir, Justify, Length, MotionValues, Position as SPosition, Style};
use super::text::{self, TextStyle};

/// An absolute box in logical px (window coordinates).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    /// This box less `[top, right, bottom, left]`.
    pub fn inset(&self, s: [f32; 4]) -> Rect {
        Rect {
            x: self.x + s[3],
            y: self.y + s[0],
            w: (self.w - s[1] - s[3]).max(0.0),
            h: (self.h - s[0] - s[2]).max(0.0),
        }
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// One element of a laid-out frame.
pub struct FNode {
    pub tag: Tag,
    pub style: Style,
    pub content: Content,
    pub on: Handlers,
    pub key: Option<String>,
    pub id: Option<String>,
    /// Stable across renders: parent identity + key (or position and tag).
    pub ident: u64,
    pub parent: Option<usize>,
    /// In paint order (z-index, then document order).
    pub children: Vec<usize>,
    /// Resolved text settings (Text elements).
    pub text: Option<TextStyle>,
    /// Inherited foreground colour.
    pub fg: Color,
    pub cursor: Cursor,
    pub pointer_none: bool,
    /// Border box.
    pub rect: Rect,
    pub padding: [f32; 4],
    pub border: [f32; 4],
    /// `motionFrom`: where the element's values start when it first appears.
    pub motion_from: Option<Box<MotionValues>>,
}

impl FNode {
    /// The content box (inside padding and border).
    pub fn content_rect(&self) -> Rect {
        let p = self.padding;
        let b = self.border;
        self.rect.inset([p[0] + b[0], p[1] + b[1], p[2] + b[2], p[3] + b[3]])
    }
}

pub struct Frame {
    pub nodes: Vec<FNode>,
    pub width: f32,
    pub height: f32,
}

impl Frame {
    pub fn root(&self) -> Option<&FNode> {
        self.nodes.first()
    }
    pub fn find_id(&self, id: &str) -> Option<&FNode> {
        self.nodes.iter().find(|n| n.id.as_deref() == Some(id))
    }
}

/// Inherited values handed down while flattening.
#[derive(Clone)]
struct Inherit {
    text: TextStyle,
    fg: Color,
    cursor: Cursor,
    pointer_none: bool,
}

fn inherit(parent: &Inherit, s: &Style) -> Inherit {
    let mut t = parent.text.clone();
    if let Some(v) = &s.font_family {
        t.family.clone_from(v);
    }
    if let Some(v) = s.font_size {
        t.size = v;
    }
    if let Some(v) = s.font_weight {
        t.weight = v;
    }
    if let Some(v) = s.italic {
        t.italic = v;
    }
    if let Some(v) = s.strike {
        t.strike = v;
    }
    if let Some(v) = s.line_height {
        t.line_height = v;
    }
    if let Some(v) = s.letter_spacing {
        t.letter_spacing = v;
    }
    if let Some(v) = s.text_align {
        t.align = v;
    }
    if let Some(v) = s.white_space {
        t.white_space = v;
    }
    if let Some(v) = s.text_transform {
        t.transform = v;
    }
    if let Some(v) = s.tabular_nums {
        t.tabular = v;
    }
    // text-overflow does not inherit in CSS.
    t.ellipsis = s.ellipsis.unwrap_or(false);
    Inherit {
        text: t,
        fg: s.foreground.unwrap_or(parent.fg),
        cursor: s.cursor.unwrap_or(parent.cursor),
        pointer_none: s.pointer_none.unwrap_or(parent.pointer_none),
    }
}

fn flatten(el: El, parent: Option<usize>, index: usize, inh: &Inherit, nodes: &mut Vec<FNode>) -> usize {
    let El {
        tag,
        style,
        content,
        children,
        key,
        id,
        on,
        motion_from,
        ..
    } = el;
    let ident = {
        let mut h = DefaultHasher::new();
        parent.map(|p| nodes[p].ident).unwrap_or(0).hash(&mut h);
        match &key {
            Some(k) => ("k", k.as_str()).hash(&mut h),
            None => ("i", index, tag as u8).hash(&mut h),
        }
        h.finish()
    };
    let me = inherit(inh, &style);
    let at = nodes.len();
    nodes.push(FNode {
        tag,
        text: (tag == Tag::Text).then(|| me.text.clone()),
        fg: me.fg,
        cursor: me.cursor,
        pointer_none: me.pointer_none,
        padding: style.padding.map(|p| p.resolved()).unwrap_or_default(),
        border: style
            .border_width
            .map(|b| b.resolved().map(|v| v.max(0.0)))
            .unwrap_or_default(),
        style,
        content,
        on,
        key,
        id,
        ident,
        parent,
        children: Vec::new(),
        rect: Rect::default(),
        motion_from,
    });
    let mut kids = Vec::with_capacity(children.len());
    for (i, child) in children.into_iter().enumerate() {
        kids.push(flatten(child, Some(at), i, &me, nodes));
    }
    // Paint order: z-index, then document order (a stable sort keeps the latter).
    kids.sort_by_key(|&k| nodes[k].style.z_index.unwrap_or(0));
    nodes[at].children = kids;
    at
}

fn dim(l: Option<Length>) -> Dimension {
    match l {
        Some(Length::Px(v)) => length(v),
        Some(Length::Pct(p)) => percent(p / 100.0),
        _ => auto(),
    }
}

fn lpa(l: Option<Length>) -> LengthPercentageAuto {
    match l {
        Some(Length::Px(v)) => length(v),
        Some(Length::Pct(p)) => percent(p / 100.0),
        _ => auto(),
    }
}

fn align_items(a: Align) -> AlignItems {
    match a {
        Align::Start => AlignItems::START,
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::END,
        Align::Baseline => AlignItems::BASELINE,
        Align::Stretch => AlignItems::STRETCH,
    }
}

/// Tarve's `layout_style` for one element.
fn taffy_style(n: &FNode) -> taffy::Style {
    let s = &n.style;
    let p = n.padding;
    let b = n.border;
    let m = s.margin.map(|m| m.resolved()).unwrap_or_default();
    let mut t = taffy::Style {
        display: if s.hidden == Some(true) {
            Display::None
        } else {
            Display::Flex
        },
        flex_direction: match s
            .direction
            .unwrap_or(if n.tag == Tag::Row { Dir::Row } else { Dir::Column })
        {
            Dir::Row => FlexDirection::Row,
            Dir::RowReverse => FlexDirection::RowReverse,
            Dir::Column => FlexDirection::Column,
            Dir::ColumnReverse => FlexDirection::ColumnReverse,
        },
        box_sizing: BoxSizing::BorderBox,
        aspect_ratio: s.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0),
        flex_wrap: if s.wrap == Some(true) {
            FlexWrap::Wrap
        } else {
            FlexWrap::NoWrap
        },
        position: if s.position == Some(SPosition::Absolute) {
            Position::Absolute
        } else {
            Position::Relative
        },
        inset: taffy::Rect {
            top: lpa(s.top),
            right: lpa(s.right),
            bottom: lpa(s.bottom),
            left: lpa(s.left),
        },
        size: Size {
            width: dim(s.width),
            height: dim(s.height),
        },
        min_size: Size {
            width: lpa(s.min_width),
            height: lpa(s.min_height),
        },
        max_size: Size {
            width: lpa(s.max_width),
            height: lpa(s.max_height),
        },
        padding: taffy::Rect {
            top: length(p[0]),
            right: length(p[1]),
            bottom: length(p[2]),
            left: length(p[3]),
        },
        margin: taffy::Rect {
            top: length(m[0]),
            right: length(m[1]),
            bottom: length(m[2]),
            left: length(m[3]),
        },
        border: taffy::Rect {
            top: length(b[0]),
            right: length(b[1]),
            bottom: length(b[2]),
            left: length(b[3]),
        },
        gap: Size {
            width: length(s.column_gap.or(s.gap).unwrap_or(0.0)),
            height: length(s.row_gap.or(s.gap).unwrap_or(0.0)),
        },
        flex_grow: 0.0,
        flex_shrink: s.shrink.unwrap_or(1.0).max(0.0),
        align_items: Some(align_items(s.align.unwrap_or(Align::Stretch))),
        justify_content: Some(match s.justify.unwrap_or(Justify::Start) {
            Justify::Center => JustifyContent::CENTER,
            Justify::End => JustifyContent::END,
            Justify::Between => JustifyContent::SPACE_BETWEEN,
            Justify::Around => JustifyContent::SPACE_AROUND,
            Justify::Evenly => JustifyContent::SPACE_EVENLY,
            Justify::Stretch => JustifyContent::STRETCH,
            Justify::Start => JustifyContent::FLEX_START,
        }),
        align_self: s.align_self.map(align_items),
        ..Default::default()
    };
    // CSS `flex` shorthand, `grow`, `basis`.
    if s.flex.is_some() || s.grow.is_some() || s.basis.is_some() {
        let (mut grow, mut shrink, mut basis) = match s.flex {
            Some(f) if f.is_finite() && f >= 0.0 => (f, 1.0, length(0.0)),
            _ => (0.0, 1.0, auto()),
        };
        if let Some(g) = s.grow {
            grow = g;
        }
        if let Some(v) = s.shrink {
            shrink = v;
        }
        if s.basis.is_some() {
            basis = dim(s.basis);
        }
        t.flex_grow = grow.max(0.0);
        t.flex_shrink = shrink.max(0.0);
        t.flex_basis = basis;
    }
    if s.clip == Some(true) {
        t.overflow = TPoint {
            x: Overflow::Hidden,
            y: Overflow::Hidden,
        };
    }
    if n.tag == Tag::Scroll {
        t.overflow = TPoint {
            x: Overflow::Hidden,
            y: Overflow::Scroll,
        };
        t.scrollbar_width = 0.0;
    }
    // Replaced elements: their specified size is their automatic minimum.
    if matches!(n.tag, Tag::Image | Tag::Svg) {
        if s.min_width.is_none()
            && let Some(Length::Px(w)) = s.width
        {
            t.min_size.width = length(w);
        }
        if s.min_height.is_none()
            && let Some(Length::Px(h)) = s.height
        {
            t.min_size.height = length(h);
        }
    }
    t
}

/// Lays out `root` in a `width` × `height` window (logical px).
pub fn build(root: El, width: f32, height: f32) -> Frame {
    build_with(root, width, height, &mut |_| {})
}

/// `build`, with `hook` run on every element before layout (the window puts transitioning
/// layout values, e.g. an animated width, in its style there).
pub fn build_with(root: El, width: f32, height: f32, hook: &mut dyn FnMut(&mut FNode)) -> Frame {
    build_kept(root, width, height, hook, &mut LayoutCache::default())
}

/// Taffy's tree, kept from one frame of a window to the next. An element found again (by its
/// identity) keeps its node, and with it the sizes Taffy worked out for it: a frame lays out
/// only the elements that changed and the boxes around them. Over the magnifying dock that is
/// the row of icons, not every widget in the bar.
pub struct LayoutCache {
    tree: TaffyTree<u64>,
    kept: HashMap<u64, Kept>,
    /// Frames laid out: an element not seen in the last one is gone.
    frame: u64,
}

impl Default for LayoutCache {
    fn default() -> Self {
        LayoutCache {
            tree: TaffyTree::new(),
            kept: HashMap::new(),
            frame: 0,
        }
    }
}

/// What an element's node was made from, to tell whether it changed.
struct Kept {
    id: NodeId,
    style: taffy::Style,
    children: Vec<NodeId>,
    /// A text element's content, settings and the text engine's generation: what its size
    /// depends on (None for other elements).
    text: Option<(String, Option<TextStyle>, u64)>,
    frame: u64,
}

/// `build_with`, laid out in `cache`'s tree.
pub fn build_kept(
    root: El,
    width: f32,
    height: f32,
    hook: &mut dyn FnMut(&mut FNode),
    cache: &mut LayoutCache,
) -> Frame {
    let base = Inherit {
        text: TextStyle::default(),
        fg: Color::WHITE,
        cursor: Cursor::Auto,
        pointer_none: false,
    };
    let mut nodes = Vec::new();
    flatten(root, None, 0, &base, &mut nodes);
    for n in &mut nodes {
        hook(n);
    }

    // Each element's key in the kept tree: its identity, made unique where two share one
    // (siblings with the same key).
    let mut keys: Vec<u64> = Vec::with_capacity(nodes.len());
    let mut taken: HashSet<u64> = HashSet::with_capacity(nodes.len());
    for n in &nodes {
        // The second, third... element with one identity: keyed by how many came before it.
        let mut key = n.ident;
        let mut again = 0u32;
        while !taken.insert(key) {
            again += 1;
            let mut h = DefaultHasher::new();
            (n.ident, again).hash(&mut h);
            key = h.finish();
        }
        keys.push(key);
    }
    cache.frame += 1;
    let frame = cache.frame;
    let generation = text::generation();
    let tree = &mut cache.tree;
    let mut ids = vec![NodeId::from(0u64); nodes.len()];
    // Text elements by key, for the measure function.
    let mut texts: HashMap<u64, usize> = HashMap::new();
    // Children before parents: bottom-up in reverse pre-order.
    for i in (0..nodes.len()).rev() {
        let key = keys[i];
        let style = taffy_style(&nodes[i]);
        let leaf = nodes[i].tag == Tag::Text;
        let kids: Vec<NodeId> = if leaf {
            Vec::new()
        } else {
            // Document order for layout (paint order may differ by z-index).
            let mut kids: Vec<usize> = nodes[i].children.clone();
            kids.sort_unstable();
            kids.iter().map(|&k| ids[k]).collect()
        };
        let text = leaf.then(|| {
            texts.insert(key, i);
            (
                nodes[i].content_text().unwrap_or_default().to_string(),
                nodes[i].text.clone(),
                generation,
            )
        });
        ids[i] = match cache.kept.get_mut(&key) {
            Some(k) if k.text.is_some() == leaf => {
                // Taffy forgets what it worked out for a changed node and the boxes around it.
                if k.style != style {
                    let _ = tree.set_style(k.id, style.clone());
                    k.style = style;
                }
                if k.children != kids {
                    let _ = tree.set_children(k.id, &kids);
                    k.children = kids;
                }
                if k.text != text {
                    let _ = tree.mark_dirty(k.id);
                    k.text = text;
                }
                k.frame = frame;
                k.id
            }
            _ => {
                if let Some(old) = cache.kept.remove(&key) {
                    let _ = tree.remove(old.id);
                }
                let id = if leaf {
                    tree.new_leaf_with_context(style.clone(), key)
                } else {
                    // Children through set_children: one kept from another parent leaves it there
                    // (new_with_children would leave it listed under both).
                    tree.new_leaf(style.clone())
                        .and_then(|id| tree.set_children(id, &kids).map(|_| id))
                }
                .expect("taffy node");
                cache.kept.insert(
                    key,
                    Kept {
                        id,
                        style,
                        children: kids,
                        text,
                        frame,
                    },
                );
                id
            }
        };
    }
    // Elements gone since the last frame.
    cache.kept.retain(|_, k| {
        if k.frame != frame {
            let _ = tree.remove(k.id);
        }
        k.frame == frame
    });
    let available = Size {
        width: AvailableSpace::Definite(width),
        height: AvailableSpace::Definite(height),
    };
    let measured = tree.compute_layout_with_measure(ids[0], available, |inputs, _id, ctx, style| {
        taffy::compute_leaf_layout(
            inputs,
            style,
            |_, _| 0.0,
            |known, avail| {
                let Some(&i) = ctx.and_then(|key| texts.get(key)) else {
                    return Size::ZERO;
                };
                let (Some(text), Some(ts)) = (nodes[i].content_text(), nodes[i].text.as_ref()) else {
                    return Size::ZERO;
                };
                let width = match (known.width, avail.width) {
                    (Some(w), _) => w,
                    // Wrapping text takes the room it is given; a nowrap line keeps its full width.
                    (None, AvailableSpace::Definite(w)) if ts.wraps() => text::measure(text, ts, w.max(0.0)).0,
                    (None, AvailableSpace::Definite(_)) => text::measure(text, ts, f32::MAX).0,
                    (None, AvailableSpace::MinContent) => text::min_width(text, ts),
                    (None, AvailableSpace::MaxContent) => text::measure(text, ts, f32::MAX).0,
                };
                let height = known
                    .height
                    .unwrap_or_else(|| text::measure(text, ts, width.max(1.0)).1);
                Size { width, height }
            },
        )
    });
    if let Err(error) = measured {
        elog!("[ui] layout: {error}");
    }
    // Absolute boxes, parents first (pre-order).
    for i in 0..nodes.len() {
        let Ok(l) = tree.layout(ids[i]) else { continue };
        let (ox, oy) = nodes[i]
            .parent
            .map(|p| (nodes[p].rect.x, nodes[p].rect.y))
            .unwrap_or((0.0, 0.0));
        nodes[i].rect = Rect {
            x: ox + l.location.x,
            y: oy + l.location.y,
            w: l.size.width,
            h: l.size.height,
        };
    }
    Frame { nodes, width, height }
}

impl FNode {
    pub fn content_text(&self) -> Option<&str> {
        match &self.content {
            Content::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// The end (exclusive) of node `i`'s subtree: a node's descendants follow it in the frame.
pub fn subtree_end(frame: &Frame, i: usize) -> usize {
    let mut j = i + 1;
    'next: while j < frame.nodes.len() {
        let mut p = frame.nodes[j].parent;
        while let Some(k) = p {
            if k == i {
                j += 1;
                continue 'next;
            }
            if k < i {
                break;
            }
            p = frame.nodes[k].parent;
        }
        break;
    }
    j
}

/// How tall the content of scroll box `i` is (its children's extent plus its padding and border).
pub fn scroll_extent(frame: &Frame, i: usize) -> f32 {
    let n = &frame.nodes[i];
    let mut bottom = n.rect.y + n.padding[0] + n.border[0];
    for &c in &n.children {
        let k = &frame.nodes[c];
        if k.style.hidden == Some(true) || k.style.position == Some(SPosition::Absolute) {
            continue;
        }
        let margin = k.style.margin.map(|m| m.resolved()[2]).unwrap_or(0.0);
        bottom = bottom.max(k.rect.y + k.rect.h + margin);
    }
    bottom + n.padding[2] + n.border[2] - n.rect.y
}

/// Scrolls every `Scroll` box by its offset in `offsets` (by identity), clamped to its content,
/// moving its descendants up. Returns the clamped offsets of the boxes in this frame.
pub fn apply_scroll(frame: &mut Frame, offsets: &std::collections::HashMap<u64, f32>) -> Vec<(u64, f32, f32)> {
    let mut out = Vec::new();
    for i in 0..frame.nodes.len() {
        if frame.nodes[i].tag != Tag::Scroll {
            continue;
        }
        let ident = frame.nodes[i].ident;
        let extent = scroll_extent(frame, i);
        let max = (extent - frame.nodes[i].rect.h).max(0.0);
        let off = offsets.get(&ident).copied().unwrap_or(0.0).clamp(0.0, max);
        out.push((ident, off, max));
        if off > 0.0 {
            let end = subtree_end(frame, i);
            for n in &mut frame.nodes[i + 1..end] {
                n.rect.y -= off;
            }
        }
    }
    out
}

/// The elements under the window point (`x`, `y`), outermost first, deepest last: the hovered
/// chain, as CSS `:hover` applies to the hit box and its ancestors. Later siblings (higher in
/// paint order) win; `pointerEvents: "none"` boxes let the pointer through; a clipping box hides
/// the parts of its children outside it.
pub fn hit(frame: &Frame, x: f32, y: f32) -> Vec<usize> {
    fn walk(frame: &Frame, i: usize, x: f32, y: f32, path: &mut Vec<usize>) -> bool {
        let n = &frame.nodes[i];
        // An invisible box is out of reach, unless the hover shows it (a card's close button):
        // the pointer over it hovers it, so it is there to take the click.
        let shown_on_hover = [&n.style.hover, &n.style.group_hover]
            .into_iter()
            .flatten()
            .any(|s| s.opacity.is_some_and(|o| o > 0.0));
        if n.style.hidden == Some(true) || (n.style.opacity == Some(0.0) && !shown_on_hover) {
            return false;
        }
        let inside = n.rect.contains(x, y);
        if n.style.clip == Some(true) && !inside {
            return false;
        }
        path.push(i);
        for &c in n.children.iter().rev() {
            if walk(frame, c, x, y, path) {
                return true;
            }
        }
        if inside && !n.pointer_none {
            return true;
        }
        path.pop();
        false
    }
    let mut path = Vec::new();
    if !frame.nodes.is_empty() {
        walk(frame, 0, x, y, &mut path);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::node::{column, label, row, view};

    #[test]
    fn hit_reaches_a_box_the_hover_shows() {
        use crate::ui::style::StateStyle;
        // A card's close button, invisible until the card is hovered, and a box invisible for good.
        let tree = row()
            .s(|s| s.w(100).h(40).group())
            .child(view().s(|s| s.w(40).h(40)))
            .child(view().s(|s| s.w(24).h(24).opacity(0).group_hover(StateStyle::new().opacity(1))))
            .child(view().s(|s| s.w(24).h(24).opacity(0)));
        let f = build(tree, 100.0, 40.0);
        let at = |i: usize| {
            let r = f.nodes[i].rect;
            hit(&f, r.x + r.w / 2.0, r.y + r.h / 2.0)
        };
        assert_eq!(at(2), vec![0, 2]);
        // The pointer passes through the box invisible for good, to the row under it.
        assert_eq!(at(3), vec![0]);
    }

    #[test]
    fn rows_columns_and_flex_like_tarve() {
        let tree = row()
            .s(|s| s.w(300).h(52).padding(6).gap(6.0))
            .child(view().s(|s| s.w(40).h(40)))
            .child(view().s(|s| s.flex(1.0).h(40)))
            .child(
                column()
                    .s(|s| s.w(60))
                    .child(label("12:45", 13.0, "#fff"))
                    .child(label("seg", 12.0, "#aaa")),
            );
        let f = build(tree, 300.0, 52.0);
        let r = |i: usize| f.nodes[i].rect;
        assert_eq!(
            r(0),
            Rect {
                x: 0.0,
                y: 0.0,
                w: 300.0,
                h: 52.0
            }
        );
        assert_eq!(
            r(1),
            Rect {
                x: 6.0,
                y: 6.0,
                w: 40.0,
                h: 40.0
            }
        );
        // 300 - 12 padding - 12 gaps - 40 - 60 = 176 for the flex box.
        assert_eq!(r(2).w, 176.0);
        assert_eq!(r(3).x, 6.0 + 40.0 + 6.0 + 176.0 + 6.0);
        // Row centres its children across: the 40 px column of two text lines sits mid-height.
        let col = r(3);
        assert!((col.y + col.h / 2.0 - 26.0).abs() <= 1.0, "column {col:?}");
        // Default line height 1.5: 13 px → 19.5 rounded.
        assert!((r(4).h - 19.5).abs() <= 0.5, "line {:?}", r(4));
    }

    #[test]
    fn hit_testing_follows_paint_order_clipping_and_pointer_events() {
        let tree = view()
            .s(|s| s.w(100).h(100))
            .child(view().key("under").s(|s| s.absolute().left(0).top(0).w(50).h(50)))
            .child(view().key("over").s(|s| s.absolute().left(25).top(25).w(50).h(50)))
            .child(
                view()
                    .key("ghost")
                    .s(|s| s.absolute().left(0).top(60).w(40).h(40).pointer_none()),
            )
            .child(
                view()
                    .key("clip")
                    .s(|s| s.absolute().left(60).top(60).w(20).h(20).clip())
                    .child(view().key("outside").s(|s| s.absolute().left(30).top(0).w(10).h(10))),
            );
        let f = build(tree, 100.0, 100.0);
        let keys =
            |x: f32, y: f32| -> Vec<String> { hit(&f, x, y).iter().filter_map(|&i| f.nodes[i].key.clone()).collect() };
        assert_eq!(keys(30.0, 30.0), vec!["over"]);
        assert_eq!(keys(10.0, 10.0), vec!["under"]);
        assert_eq!(keys(10.0, 70.0), Vec::<String>::new());
        assert_eq!(hit(&f, 10.0, 70.0), vec![0]);
        // The clipped child sticks out at x 90..100 but cannot be hit there.
        assert_eq!(keys(95.0, 65.0), Vec::<String>::new());
    }

    #[test]
    fn kept_layout_matches_a_fresh_one() {
        // Two siblings with one key; a text moves from one to the other, changes and goes.
        let tree = |under_second: bool, words: Option<&str>| {
            let text = words.map(|w| label(w, 12.0, "#fff").key("t"));
            let a = row().key("dup").s(|s| s.gap(4.0).padding(2.0));
            let b = row().key("dup").s(|s| s.gap(4.0).padding(3.0));
            let (a, b) = match (under_second, text) {
                (false, Some(t)) => (a.child(t), b),
                (true, Some(t)) => (a, b.child(t)),
                (_, None) => (a, b),
            };
            row()
                .s(|s| s.w(300).h(60))
                .child(a)
                .child(view().s(|s| s.w(10).h(10)))
                .child(b)
        };
        let steps = [
            (false, Some("one")),
            (true, Some("one")),
            (true, Some("three three three")),
            (false, None),
            (false, Some("x")),
            (true, Some("x")),
        ];
        let mut cache = LayoutCache::default();
        for (under_second, words) in steps {
            let kept = build_kept(tree(under_second, words), 300.0, 60.0, &mut |_| {}, &mut cache);
            let fresh = build(tree(under_second, words), 300.0, 60.0);
            let rects = |f: &Frame| f.nodes.iter().map(|n| (n.ident, n.rect)).collect::<Vec<_>>();
            assert_eq!(rects(&kept), rects(&fresh), "{under_second} {words:?}");
        }
    }

    #[test]
    fn absolute_children_and_identity() {
        let tree = view()
            .s(|s| s.w(100).h(100))
            .child(view().key("a").s(|s| s.absolute().left(10).top(20).w(5).h(5)));
        let f = build(tree, 100.0, 100.0);
        assert_eq!(
            f.nodes[1].rect,
            Rect {
                x: 10.0,
                y: 20.0,
                w: 5.0,
                h: 5.0
            }
        );
        let again = build(view().s(|s| s.w(100).h(100)).child(view().key("a")), 100.0, 100.0);
        assert_eq!(f.nodes[1].ident, again.nodes[1].ident);
    }
}
