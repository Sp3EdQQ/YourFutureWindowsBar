//! Paints a laid-out frame with Direct2D: backgrounds, borders and per-corner radii, opacity
//! groups, translate/scale transforms about the box centre, `overflow: hidden` clipping (rounded),
//! text, images and SVG shapes, box shadows. Works on any `ID2D1RenderTarget` (window or
//! offscreen).

use std::collections::{HashMap, HashSet};
use std::mem::ManuallyDrop;

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_FILL_MODE_ALTERNATE,
    D2D1_FILL_MODE_WINDING, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE, D2D1_CAP_STYLE_FLAT,
    D2D1_CAP_STYLE_ROUND, D2D1_CAP_STYLE_SQUARE, D2D1_DASH_STYLE_CUSTOM, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
    D2D1_LINE_JOIN_BEVEL, D2D1_LINE_JOIN_MITER, D2D1_LINE_JOIN_ROUND, D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1Bitmap, ID2D1Factory, ID2D1Geometry, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{Interface, Result};

use super::color::Color;
use super::image::Pixels;
use super::layout::{FNode, Frame, Rect};
use super::node::{Content, Fit};
use super::style::{Radius, Shadow, StateStyle, Transform};
use super::svg::{Geometry, LineCap, LineJoin, Paint, Seg, Svg};
use super::text;

/// What a render target keeps between frames: Direct2D bitmaps of `Pixels` (by id), SVG shapes
/// made into geometry and gradient brushes (by content). Views build their icons, charts and
/// gradients anew every frame; each is turned into Direct2D objects once while it stays drawn.
/// Valid for one render target (cleared on device loss).
#[derive(Default)]
pub struct BitmapCache {
    bitmaps: HashMap<u64, ID2D1Bitmap>,
    /// Ids drawn this frame: the rest are dropped after it.
    used: Vec<u64>,
    /// SVG shapes' geometry by a hash of the shape (its geometry kept to tell collisions apart).
    shapes: HashMap<u64, (Geometry, ID2D1Geometry)>,
    shapes_used: HashSet<u64>,
    /// Stroke styles by cap, join and dash pattern.
    strokes: HashMap<(u8, u8, Vec<u32>), ID2D1StrokeStyle>,
    /// Linear gradient brushes by their stops and line (bit patterns).
    gradients: HashMap<Vec<u32>, ID2D1LinearGradientBrush>,
    gradients_used: HashSet<Vec<u32>>,
}

impl BitmapCache {
    pub fn clear(&mut self) {
        self.bitmaps.clear();
        self.shapes.clear();
        self.strokes.clear();
        self.gradients.clear();
    }
}

thread_local! {
    /// Every rounded clip as a layer, as before the shortcut (`--dock-bench` draws its pictures
    /// both ways, to show that the shortcut changes no pixel).
    static LAYER_CLIPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `--dock-bench`: every rounded clip drawn as a layer (`true`), or as it is drawn normally.
pub fn set_layer_clips(on: bool) {
    LAYER_CLIPS.with(|c| c.set(on));
}

/// A hash of an SVG shape's geometry (coordinates by their bits).
fn geometry_key(g: &Geometry) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    fn put(h: &mut DefaultHasher, tag: u8, values: &[f32]) {
        tag.hash(h);
        for v in values {
            v.to_bits().hash(h);
        }
    }
    let mut h = DefaultHasher::new();
    match g {
        Geometry::Path(segs) => {
            put(&mut h, 0, &[]);
            for s in segs {
                match *s {
                    Seg::Move(x, y) => put(&mut h, 1, &[x, y]),
                    Seg::Line(x, y) => put(&mut h, 2, &[x, y]),
                    Seg::Cubic(a, b, c, d, e, f) => put(&mut h, 3, &[a, b, c, d, e, f]),
                    Seg::Quad(a, b, c, d) => put(&mut h, 4, &[a, b, c, d]),
                    Seg::Arc(rx, ry, rot, large, sweep, x, y) => {
                        put(&mut h, 5, &[rx, ry, rot, x, y]);
                        (large, sweep).hash(&mut h);
                    }
                    Seg::Close => put(&mut h, 6, &[]),
                }
            }
        }
        Geometry::Circle { cx, cy, r } => put(&mut h, 7, &[*cx, *cy, *r]),
        Geometry::Rect { x, y, w, h: rh, rx } => put(&mut h, 8, &[*x, *y, *w, *rh, *rx]),
        Geometry::Line { x1, y1, x2, y2 } => put(&mut h, 9, &[*x1, *y1, *x2, *y2]),
        Geometry::Poly { points, closed } => {
            put(&mut h, 10, &[]);
            closed.hash(&mut h);
            for &(x, y) in points {
                put(&mut h, 11, &[x, y]);
            }
        }
    }
    h.finish()
}

/// The box `r` grown by `d` on every side.
fn grown(r: Rect, d: f32) -> Rect {
    Rect {
        x: r.x - d,
        y: r.y - d,
        w: r.w + 2.0 * d,
        h: r.h + 2.0 * d,
    }
}

/// The smallest box holding `a` and `b`.
fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Whether node `n` may be drawn moved or scaled (a transform of its own, in a state or an
/// animation, or one it starts from): where it lands is only known while it is painted.
fn may_transform(n: &FNode) -> bool {
    let moves = |t: Option<Transform>| t.is_some_and(|t| !t.is_identity());
    let s = &n.style;
    let state = |st: &Option<Box<StateStyle>>| st.as_ref().is_some_and(|st| moves(st.transform));
    moves(s.transform)
        || state(&s.hover)
        || state(&s.active)
        || state(&s.focus)
        || state(&s.group_hover)
        || s.transition_for(super::style::Prop::Transform).is_some()
        || s.animation
            .as_ref()
            .is_some_and(|a| moves(a.from.transform) || a.to.as_ref().is_some_and(|t| moves(t.transform)))
        || n.motion_from.as_ref().is_some_and(|m| moves(m.transform))
}

/// How far node `n`'s box shadows (its own or a state's) reach past its box.
fn shadow_reach(n: &FNode) -> f32 {
    let s = &n.style;
    let reach = |list: &Option<Vec<Shadow>>| {
        list.iter()
            .flatten()
            .map(|sh| sh.x.abs().max(sh.y.abs()) + sh.spread.max(0.0) + sh.blur.max(0.0))
            .fold(0.0f32, f32::max)
    };
    let state = |st: &Option<Box<StateStyle>>| st.as_ref().map_or(0.0, |st| reach(&st.box_shadow));
    reach(&s.box_shadow)
        .max(state(&s.hover))
        .max(state(&s.active))
        .max(state(&s.focus))
        .max(state(&s.group_hover))
}

/// Whether box `e` stays inside the rounded box `b` (radii `radius`) by `margin` or more.
fn inside_rounded(e: Rect, b: Rect, radius: Radius, margin: f32) -> bool {
    if e.x < b.x + margin || e.y < b.y + margin || e.x + e.w > b.x + b.w - margin || e.y + e.h > b.y + b.h - margin {
        return false;
    }
    // Radii as `box_geometry` clamps them.
    let limit = (b.w / 2.0).min(b.h / 2.0).max(0.0);
    let [tl, tr, br, bl] = radius.0.map(|v| v.clamp(0.0, limit));
    // Each corner: its radius and how far `e` keeps from that corner of `b` along x and y.
    let corners = [
        (tl, e.x - b.x, e.y - b.y),
        (tr, b.x + b.w - (e.x + e.w), e.y - b.y),
        (br, b.x + b.w - (e.x + e.w), b.y + b.h - (e.y + e.h)),
        (bl, e.x - b.x, b.y + b.h - (e.y + e.h)),
    ];
    corners.iter().all(|&(r, dx, dy)| {
        // Clear of the corner's square, or inside its arc by the margin.
        dx >= r || dy >= r || ((r - dx).powi(2) + (r - dy).powi(2)).sqrt() <= r - margin
    })
}

fn rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn mul(a: &Matrix3x2, b: &Matrix3x2) -> Matrix3x2 {
    Matrix3x2 {
        M11: a.M11 * b.M11 + a.M12 * b.M21,
        M12: a.M11 * b.M12 + a.M12 * b.M22,
        M21: a.M21 * b.M11 + a.M22 * b.M21,
        M22: a.M21 * b.M12 + a.M22 * b.M22,
        M31: a.M31 * b.M11 + a.M32 * b.M21 + b.M31,
        M32: a.M31 * b.M12 + a.M32 * b.M22 + b.M32,
    }
}

fn scale_translate(sx: f32, sy: f32, tx: f32, ty: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: sx,
        M12: 0.0,
        M21: 0.0,
        M22: sy,
        M31: tx,
        M32: ty,
    }
}

/// The resolved paint of a node: its style with hover/active states and running transitions.
pub type PaintOf<'a> = &'a dyn Fn(usize, &FNode) -> StateStyle;

pub struct Painter<'a> {
    rt: &'a ID2D1RenderTarget,
    factory: ID2D1Factory,
    brush: ID2D1SolidColorBrush,
    bitmaps: &'a mut BitmapCache,
}

impl<'a> Painter<'a> {
    pub fn new(rt: &'a ID2D1RenderTarget, bitmaps: &'a mut BitmapCache) -> Result<Painter<'a>> {
        unsafe {
            let factory = rt.GetFactory()?;
            let brush = rt.CreateSolidColorBrush(&Color::WHITE.d2d(), None)?;
            // Grayscale: ClearType needs an opaque background, the dock draws on transparency.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Painter {
                rt,
                factory,
                brush,
                bitmaps,
            })
        }
    }

    /// Paints the frame (the caller has called BeginDraw and cleared).
    pub fn paint(&mut self, frame: &Frame, paint_of: PaintOf) -> Result<()> {
        self.bitmaps.used.clear();
        self.bitmaps.shapes_used.clear();
        self.bitmaps.gradients_used.clear();
        if !frame.nodes.is_empty() {
            let base = Matrix3x2::identity();
            self.node(frame, 0, &base, paint_of)?;
        }
        let c = &mut *self.bitmaps;
        let used = std::mem::take(&mut c.used);
        c.bitmaps.retain(|id, _| used.contains(id));
        c.shapes.retain(|k, _| c.shapes_used.contains(k));
        c.gradients.retain(|k, _| c.gradients_used.contains(k));
        if c.strokes.len() > 64 {
            c.strokes.clear();
        }
        Ok(())
    }

    /// Whether the descendants of node `i` all draw inside the rounded box `inner` (radii
    /// `radius`), at least a pixel from its edge: a rounded clip there then cuts nothing.
    fn content_inside(&self, frame: &Frame, i: usize, inner: Rect, radius: Radius, paint_of: PaintOf) -> bool {
        let mut stack: Vec<usize> = frame.nodes[i].children.clone();
        while let Some(k) = stack.pop() {
            let n = &frame.nodes[k];
            if n.style.hidden == Some(true) {
                continue;
            }
            // A transform it may have, or has now (a transition still easing after its style
            // dropped it).
            if may_transform(n) || paint_of(k, n).transform.is_some_and(|t| !t.is_identity()) {
                return false;
            }
            let mut e = grown(n.rect, shadow_reach(n));
            match &n.content {
                Content::Text(t) => {
                    let Some(ts) = &n.text else { continue };
                    let c = n.content_rect();
                    match text::ink(t, ts, c.w.max(1.0)) {
                        Some(ink) => {
                            e = union(
                                e,
                                Rect {
                                    x: c.x + ink.x,
                                    y: c.y + ink.y,
                                    w: ink.w,
                                    h: ink.h,
                                },
                            )
                        }
                        None => return false,
                    }
                }
                // Strokes reach past the view box, shapes may lie outside it: a quarter more.
                Content::Svg(_) => e = grown(e, e.w.max(e.h) * 0.25 + 2.0),
                _ => {}
            }
            if !inside_rounded(e, inner, radius, 1.0) {
                return false;
            }
            // A box that clips keeps its children inside it.
            if n.style.clip != Some(true) && n.tag != super::node::Tag::Scroll {
                stack.extend(n.children.iter().copied());
            }
        }
        true
    }

    fn set_color(&self, c: Color) {
        unsafe { self.brush.SetColor(&c.d2d()) };
    }

    fn node(&mut self, frame: &Frame, i: usize, base: &Matrix3x2, paint_of: PaintOf) -> Result<()> {
        let n = &frame.nodes[i];
        if n.style.hidden == Some(true) {
            return Ok(());
        }
        let paint = paint_of(i, n);
        let opacity = paint.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let r = n.rect;
        // Transform about the box centre (CSS transform-origin 50% 50%).
        let matrix = match paint.transform.filter(|t| !t.is_identity()) {
            Some(Transform { x, y, scale_x, scale_y }) => {
                let (cx, cy) = r.center();
                let local = mul(
                    &scale_translate(1.0, 1.0, -cx, -cy),
                    &scale_translate(scale_x, scale_y, cx + x, cy + y),
                );
                mul(&local, base)
            }
            None => *base,
        };
        unsafe { self.rt.SetTransform(&matrix) };
        let group = opacity < 1.0;
        if group {
            self.push_layer(r, None, opacity)?;
        }
        let radius = n.style.radius.unwrap_or_default();
        // Shadows under the box, then its background and border.
        for shadow in paint.box_shadow.iter().flatten() {
            self.shadow(r, radius, shadow)?;
        }
        if let Some(bg) = paint.background.filter(|c| c.is_visible()) {
            self.set_color(bg);
            self.fill_box(r, radius)?;
        } else if let Some(g) = &n.style.gradient {
            self.fill_gradient(r, radius, g)?;
        }
        let bw = n.border;
        if let Some(bc) = paint.border_color.filter(|c| c.is_visible())
            && bw.iter().any(|w| *w > 0.0)
        {
            self.set_color(bc);
            self.border(r, radius, bw)?;
        }
        // Content.
        let fg = paint.foreground.unwrap_or(n.fg);
        match &n.content {
            Content::Text(t) => {
                if let Some(ts) = &n.text {
                    let c = n.content_rect();
                    let layout = text::layout(t, ts, c.w.max(1.0))?;
                    self.set_color(fg);
                    unsafe {
                        self.rt.DrawTextLayout(
                            pt(c.x, c.y),
                            &layout,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        )
                    };
                }
            }
            Content::Image(px, fit) => self.image(n.content_rect(), radius, px, *fit)?,
            Content::Svg(svg) => self.svg(n.content_rect(), svg, &matrix)?,
            Content::None => {}
        }
        // Children, clipped to the padding box when the box clips. A rounded clip needs a layer,
        // which costs much more than all the rest of a tile: a plain rectangle does where the
        // children keep clear of the rounded corners (they cannot reach them to be cut).
        let clip = n.style.clip == Some(true) && !n.children.is_empty();
        let inner = r.inset(bw);
        let rounded_clip = clip
            && !radius.is_zero()
            && (LAYER_CLIPS.with(|c| c.get())
                || !self.content_inside(frame, i, inner, inset_radius(radius, bw), paint_of));
        if clip {
            if rounded_clip {
                let shape = self.box_geometry(inner, inset_radius(radius, bw))?;
                self.push_layer(inner, Some(shape), 1.0)?;
            } else {
                unsafe {
                    self.rt
                        .PushAxisAlignedClip(&rect_f(inner), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
                };
            }
        }
        for &child in &n.children {
            self.node(frame, child, &matrix, paint_of)?;
        }
        unsafe {
            self.rt.SetTransform(&matrix);
            if clip {
                if rounded_clip {
                    self.rt.PopLayer();
                } else {
                    self.rt.PopAxisAlignedClip();
                }
            }
            if group {
                self.rt.PopLayer();
            }
            self.rt.SetTransform(base);
        }
        Ok(())
    }

    fn push_layer(&self, r: Rect, mask: Option<ID2D1Geometry>, opacity: f32) -> Result<()> {
        let params = D2D1_LAYER_PARAMETERS {
            contentBounds: rect_f(r),
            geometricMask: ManuallyDrop::new(mask),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        unsafe { self.rt.PushLayer(&params, None) };
        drop(ManuallyDrop::into_inner(params.geometricMask));
        Ok(())
    }

    /// A rounded box as geometry (per-corner radii, clamped to fit).
    fn box_geometry(&self, r: Rect, radius: Radius) -> Result<ID2D1Geometry> {
        unsafe {
            if let Some(u) = radius.uniform() {
                let u = u.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
                let g = self.factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                    rect: rect_f(r),
                    radiusX: u,
                    radiusY: u,
                })?;
                return g.cast();
            }
            let geom: ID2D1PathGeometry = self.factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            let limit = (r.w / 2.0).min(r.h / 2.0);
            let [tl, tr, br, bl] = radius.0.map(|v| v.clamp(0.0, limit));
            let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
            let arc = |x: f32, y: f32, rad: f32| D2D1_ARC_SEGMENT {
                point: pt(x, y),
                size: D2D_SIZE_F {
                    width: rad,
                    height: rad,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            };
            sink.BeginFigure(pt(x0 + tl, y0), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(pt(x1 - tr, y0));
            if tr > 0.0 {
                sink.AddArc(&arc(x1, y0 + tr, tr));
            }
            sink.AddLine(pt(x1, y1 - br));
            if br > 0.0 {
                sink.AddArc(&arc(x1 - br, y1, br));
            }
            sink.AddLine(pt(x0 + bl, y1));
            if bl > 0.0 {
                sink.AddArc(&arc(x0, y1 - bl, bl));
            }
            sink.AddLine(pt(x0, y0 + tl));
            if tl > 0.0 {
                sink.AddArc(&arc(x0 + tl, y0, tl));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            geom.cast()
        }
    }

    /// A CSS box shadow, its blur drawn as layers of the box grown from half the blur inside its
    /// edge to half outside, so the shade falls off across the blur as a Gaussian's does. As in
    /// CSS it is drawn only outside the box: a translucent background shows what is behind it,
    /// not a shadow under it.
    fn shadow(&self, r: Rect, radius: Radius, s: &Shadow) -> Result<()> {
        if !s.color.is_visible() {
            return Ok(());
        }
        let blur = s.blur.max(0.0);
        let layers = (blur.ceil() as usize).clamp(1, 8);
        let a = s.color.a.clamp(0.0, 1.0);
        // Each layer's alpha so that all of them stacked give the shadow's own.
        let per = 1.0 - (1.0 - a).powf(1.0 / layers as f32);
        // The outermost layer's reach; the box is cut out of that area (even-odd fill).
        let reach = (s.spread + blur * ((layers as f32 - 0.5) / layers as f32 - 0.5)).max(0.0);
        let outer = Rect {
            x: r.x + s.x - reach,
            y: r.y + s.y - reach,
            w: r.w + 2.0 * reach,
            h: r.h + 2.0 * reach,
        };
        if outer.w <= 0.0 || outer.h <= 0.0 {
            return Ok(());
        }
        let cut: ID2D1Geometry = unsafe {
            let area: ID2D1Geometry = self.factory.CreateRectangleGeometry(&rect_f(outer))?.cast()?;
            let hole = self.box_geometry(r, radius)?;
            self.factory
                .CreateGeometryGroup(D2D1_FILL_MODE_ALTERNATE, &[Some(area), Some(hole)])?
                .cast()?
        };
        self.push_layer(outer, Some(cut), 1.0)?;
        let drawn = self.shadow_layers(r, radius, s, blur, layers, per);
        unsafe { self.rt.PopLayer() };
        drawn
    }

    fn shadow_layers(&self, r: Rect, radius: Radius, s: &Shadow, blur: f32, layers: usize, per: f32) -> Result<()> {
        for j in 0..layers {
            let t = (j as f32 + 0.5) / layers as f32;
            let grow = s.spread + blur * (t - 0.5);
            let shade = Rect {
                x: r.x + s.x - grow,
                y: r.y + s.y - grow,
                w: r.w + 2.0 * grow,
                h: r.h + 2.0 * grow,
            };
            if shade.w <= 0.0 || shade.h <= 0.0 {
                continue;
            }
            self.set_color(Color { a: per, ..s.color });
            self.fill_box(shade, Radius(radius.0.map(|v| (v + grow).max(0.0))))?;
        }
        Ok(())
    }

    fn fill_box(&self, r: Rect, radius: Radius) -> Result<()> {
        unsafe {
            if radius.is_zero() {
                self.rt.FillRectangle(&rect_f(r), &self.brush);
            } else if let Some(u) = radius.uniform() {
                let u = u.min(r.w / 2.0).min(r.h / 2.0);
                self.rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: rect_f(r),
                        radiusX: u,
                        radiusY: u,
                    },
                    &self.brush,
                );
            } else {
                let g = self.box_geometry(r, radius)?;
                self.rt.FillGeometry(&g, &self.brush, None);
            }
        }
        Ok(())
    }

    /// A CSS border inside the border box: a ring between the box and its inset by the widths.
    fn border(&self, r: Rect, radius: Radius, bw: [f32; 4]) -> Result<()> {
        unsafe {
            let uniform = bw.iter().all(|w| (*w - bw[0]).abs() < 0.001);
            if uniform && radius.uniform().is_some() {
                let w = bw[0];
                let half = w / 2.0;
                let inner = r.inset([half; 4]);
                let u = (radius.0[0] - half).max(0.0).min(inner.w / 2.0).min(inner.h / 2.0);
                self.rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: rect_f(inner),
                        radiusX: u,
                        radiusY: u,
                    },
                    &self.brush,
                    w,
                    None,
                );
                return Ok(());
            }
            // Uneven sides (a divider on one side): outer shape minus inner shape.
            let outer = self.box_geometry(r, radius)?;
            let inner = self.box_geometry(r.inset(bw), inset_radius(radius, bw))?;
            let ring: ID2D1PathGeometry = self.factory.CreatePathGeometry()?;
            let sink = ring.Open()?;
            outer.CombineWithGeometry(
                &inner,
                windows::Win32::Graphics::Direct2D::D2D1_COMBINE_MODE_EXCLUDE,
                None,
                0.25,
                &sink,
            )?;
            sink.Close()?;
            self.rt.FillGeometry(&ring, &self.brush, None);
        }
        Ok(())
    }

    fn bitmap(&mut self, px: &Pixels) -> Result<ID2D1Bitmap> {
        self.bitmaps.used.push(px.id);
        if let Some(b) = self.bitmaps.bitmaps.get(&px.id) {
            return Ok(b.clone());
        }
        let data = px.to_pbgra();
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let b = unsafe {
            self.rt.CreateBitmap(
                D2D_SIZE_U {
                    width: px.width,
                    height: px.height,
                },
                Some(data.as_ptr() as *const _),
                px.width * 4,
                &props,
            )?
        };
        self.bitmaps.bitmaps.insert(px.id, b.clone());
        Ok(b)
    }

    fn image(&mut self, c: Rect, radius: Radius, px: &Pixels, fit: Fit) -> Result<()> {
        if px.width == 0 || px.height == 0 || c.w <= 0.0 || c.h <= 0.0 {
            return Ok(());
        }
        let bitmap = self.bitmap(px)?;
        let (iw, ih) = (px.width as f32, px.height as f32);
        let (dest, src) = match fit {
            Fit::Fill => (
                c,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: iw,
                    h: ih,
                },
            ),
            Fit::Contain => {
                let k = (c.w / iw).min(c.h / ih);
                let (w, h) = (iw * k, ih * k);
                (
                    Rect {
                        x: c.x + (c.w - w) / 2.0,
                        y: c.y + (c.h - h) / 2.0,
                        w,
                        h,
                    },
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: iw,
                        h: ih,
                    },
                )
            }
            Fit::Cover => {
                let k = (c.w / iw).max(c.h / ih);
                let (sw, sh) = (c.w / k, c.h / k);
                (
                    c,
                    Rect {
                        x: (iw - sw) / 2.0,
                        y: (ih - sh) / 2.0,
                        w: sw,
                        h: sh,
                    },
                )
            }
        };
        let rounded = !radius.is_zero();
        if rounded {
            let g = self.box_geometry(c, radius)?;
            self.push_layer(c, Some(g), 1.0)?;
        }
        unsafe {
            self.rt.DrawBitmap(
                &bitmap,
                Some(&rect_f(dest)),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&rect_f(src)),
            );
            if rounded {
                self.rt.PopLayer();
            }
        }
        Ok(())
    }

    fn svg(&mut self, c: Rect, svg: &Svg, outer: &Matrix3x2) -> Result<()> {
        let [vx, vy, vw, vh] = svg.view_box;
        if vw <= 0.0 || vh <= 0.0 {
            return Ok(());
        }
        // preserveAspectRatio="xMidYMid meet".
        let k = (c.w / vw).min(c.h / vh);
        let ox = c.x + (c.w - vw * k) / 2.0 - vx * k;
        let oy = c.y + (c.h - vh * k) / 2.0 - vy * k;
        let m = mul(&scale_translate(k, k, ox, oy), outer);
        unsafe { self.rt.SetTransform(&m) };
        for shape in &svg.shapes {
            let geometry = self.cached_geometry(&shape.geometry)?;
            let p = &shape.paint;
            if let Some((from, to, [x1, y1, x2, y2])) = p.gradient {
                let brush = self.linear(from, to, x1, y1, x2, y2)?;
                unsafe { self.rt.FillGeometry(&geometry, &brush, None) };
            } else if let Some(fill) = p.fill.filter(|c| c.is_visible())
                && !matches!(shape.geometry, Geometry::Line { .. })
            {
                self.set_color(fill);
                unsafe { self.rt.FillGeometry(&geometry, &self.brush, None) };
            }
            if let Some(stroke) = p.stroke.filter(|c| c.is_visible())
                && p.stroke_width > 0.0
            {
                self.set_color(stroke);
                let style = self.stroke_style(p)?;
                unsafe {
                    self.rt
                        .DrawGeometry(&geometry, &self.brush, p.stroke_width, style.as_ref())
                };
            }
        }
        unsafe { self.rt.SetTransform(outer) };
        Ok(())
    }

    /// A CSS linear gradient over the box: the gradient line through the centre at the CSS angle,
    /// as long as the box's extent along it.
    fn fill_gradient(&mut self, r: Rect, radius: Radius, g: &super::style::Gradient) -> Result<()> {
        let a = g.angle.to_radians();
        let (dx, dy) = (a.sin(), -a.cos());
        let len = (r.w * dx).abs() + (r.h * dy).abs();
        let (cx, cy) = r.center();
        let stops: Vec<D2D1_GRADIENT_STOP> = g
            .resolved()
            .into_iter()
            .map(|(c, p)| D2D1_GRADIENT_STOP {
                position: p,
                color: c.d2d(),
            })
            .collect();
        let brush = self.gradient_brush(
            &stops,
            pt(cx - dx * len / 2.0, cy - dy * len / 2.0),
            pt(cx + dx * len / 2.0, cy + dy * len / 2.0),
        )?;
        unsafe {
            let shape = self.box_geometry(r, radius)?;
            self.rt.FillGeometry(&shape, &brush, None);
        }
        Ok(())
    }

    /// A two-stop linear gradient brush between two points (current transform space).
    fn linear(
        &mut self,
        from: Color,
        to: Color,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    ) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: from.d2d(),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to.d2d(),
            },
        ];
        self.gradient_brush(&stops, pt(x1, y1), pt(x2, y2))
    }

    /// A linear gradient brush through `stops` from `start` to `end`, made once while it is drawn.
    fn gradient_brush(
        &mut self,
        stops: &[D2D1_GRADIENT_STOP],
        start: D2D_POINT_2F,
        end: D2D_POINT_2F,
    ) -> Result<ID2D1LinearGradientBrush> {
        use windows::Win32::Graphics::Direct2D::{
            D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
        };
        let mut key: Vec<u32> = Vec::with_capacity(stops.len() * 5 + 4);
        for s in stops {
            key.extend([s.position, s.color.r, s.color.g, s.color.b, s.color.a].map(f32::to_bits));
        }
        key.extend([start.x, start.y, end.x, end.y].map(f32::to_bits));
        if let Some(b) = self.bitmaps.gradients.get(&key) {
            let b = b.clone();
            self.bitmaps.gradients_used.insert(key);
            return Ok(b);
        }
        let brush = unsafe {
            let collection = self
                .rt
                .CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: start,
                endPoint: end,
            };
            self.rt.CreateLinearGradientBrush(&props, None, &collection)?
        };
        self.bitmaps.gradients_used.insert(key.clone());
        self.bitmaps.gradients.insert(key, brush.clone());
        Ok(brush)
    }

    /// An SVG shape's geometry, made once while it is drawn.
    fn cached_geometry(&mut self, g: &Geometry) -> Result<ID2D1Geometry> {
        let key = geometry_key(g);
        self.bitmaps.shapes_used.insert(key);
        if let Some((known, geometry)) = self.bitmaps.shapes.get(&key)
            && known == g
        {
            return Ok(geometry.clone());
        }
        let geometry = self.shape_geometry(g)?;
        self.bitmaps.shapes.insert(key, (g.clone(), geometry.clone()));
        Ok(geometry)
    }

    fn stroke_style(&mut self, p: &Paint) -> Result<Option<ID2D1StrokeStyle>> {
        if p.cap == LineCap::Butt && p.join == LineJoin::Miter && p.dash.is_empty() {
            return Ok(None);
        }
        let cap: D2D1_CAP_STYLE = match p.cap {
            LineCap::Butt => D2D1_CAP_STYLE_FLAT,
            LineCap::Round => D2D1_CAP_STYLE_ROUND,
            LineCap::Square => D2D1_CAP_STYLE_SQUARE,
        };
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: cap,
            endCap: cap,
            dashCap: cap,
            lineJoin: match p.join {
                LineJoin::Miter => D2D1_LINE_JOIN_MITER,
                LineJoin::Round => D2D1_LINE_JOIN_ROUND,
                LineJoin::Bevel => D2D1_LINE_JOIN_BEVEL,
            },
            miterLimit: 4.0,
            dashStyle: if p.dash.is_empty() {
                D2D1_DASH_STYLE_SOLID
            } else {
                D2D1_DASH_STYLE_CUSTOM
            },
            dashOffset: 0.0,
        };
        // Direct2D dashes are in stroke widths, SVG's in user units.
        let dashes: Vec<f32> = p.dash.iter().map(|d| d / p.stroke_width.max(0.001)).collect();
        let key = (
            p.cap as u8,
            p.join as u8,
            dashes.iter().map(|d| d.to_bits()).collect::<Vec<u32>>(),
        );
        if let Some(style) = self.bitmaps.strokes.get(&key) {
            return Ok(Some(style.clone()));
        }
        let style = unsafe {
            self.factory
                .CreateStrokeStyle(&props, (!dashes.is_empty()).then_some(dashes.as_slice()))?
        };
        self.bitmaps.strokes.insert(key, style.clone());
        Ok(Some(style))
    }

    fn shape_geometry(&self, g: &Geometry) -> Result<ID2D1Geometry> {
        unsafe {
            match g {
                Geometry::Circle { cx, cy, r } => self
                    .factory
                    .CreateEllipseGeometry(&D2D1_ELLIPSE {
                        point: pt(*cx, *cy),
                        radiusX: *r,
                        radiusY: *r,
                    })?
                    .cast(),
                Geometry::Rect { x, y, w, h, rx } => self.box_geometry(
                    Rect {
                        x: *x,
                        y: *y,
                        w: *w,
                        h: *h,
                    },
                    Radius::from(*rx),
                ),
                Geometry::Line { x1, y1, x2, y2 } => {
                    let segs = [Seg::Move(*x1, *y1), Seg::Line(*x2, *y2)];
                    self.path_geometry(&segs)
                }
                Geometry::Poly { points, closed } => {
                    let mut segs: Vec<Seg> = points
                        .iter()
                        .enumerate()
                        .map(|(i, &(x, y))| if i == 0 { Seg::Move(x, y) } else { Seg::Line(x, y) })
                        .collect();
                    if *closed {
                        segs.push(Seg::Close);
                    }
                    self.path_geometry(&segs)
                }
                Geometry::Path(segs) => self.path_geometry(segs),
            }
        }
    }

    fn path_geometry(&self, segs: &[Seg]) -> Result<ID2D1Geometry> {
        unsafe {
            let geom: ID2D1PathGeometry = self.factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            let mut open = false;
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let (mut sx, mut sy) = (0.0f32, 0.0f32);
            let begin = |open: &mut bool, x: f32, y: f32| {
                if !*open {
                    sink.BeginFigure(pt(x, y), D2D1_FIGURE_BEGIN_FILLED);
                    *open = true;
                }
            };
            for seg in segs {
                match *seg {
                    Seg::Move(nx, ny) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            open = false;
                        }
                        (x, y, sx, sy) = (nx, ny, nx, ny);
                    }
                    Seg::Line(nx, ny) => {
                        begin(&mut open, x, y);
                        sink.AddLine(pt(nx, ny));
                        (x, y) = (nx, ny);
                    }
                    Seg::Cubic(x1, y1, x2, y2, nx, ny) => {
                        begin(&mut open, x, y);
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: pt(x1, y1),
                            point2: pt(x2, y2),
                            point3: pt(nx, ny),
                        });
                        (x, y) = (nx, ny);
                    }
                    Seg::Quad(x1, y1, nx, ny) => {
                        begin(&mut open, x, y);
                        sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                            point1: pt(x1, y1),
                            point2: pt(nx, ny),
                        });
                        (x, y) = (nx, ny);
                    }
                    Seg::Arc(rx, ry, rot, large, sweep, nx, ny) => {
                        begin(&mut open, x, y);
                        if rx == 0.0 || ry == 0.0 {
                            sink.AddLine(pt(nx, ny));
                        } else {
                            sink.AddArc(&D2D1_ARC_SEGMENT {
                                point: pt(nx, ny),
                                size: D2D_SIZE_F { width: rx, height: ry },
                                rotationAngle: rot,
                                sweepDirection: if sweep {
                                    D2D1_SWEEP_DIRECTION_CLOCKWISE
                                } else {
                                    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                                },
                                arcSize: if large {
                                    D2D1_ARC_SIZE_LARGE
                                } else {
                                    D2D1_ARC_SIZE_SMALL
                                },
                            });
                        }
                        (x, y) = (nx, ny);
                    }
                    Seg::Close => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                        (x, y) = (sx, sy);
                    }
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            geom.cast()
        }
    }
}

/// Inner corner radii of a box with borders (CSS: outer radius less the adjoining border).
fn inset_radius(r: Radius, bw: [f32; 4]) -> Radius {
    let [t, rt, b, l] = bw;
    let [tl, tr, br, bl] = r.0;
    Radius([
        (tl - t.max(l)).max(0.0),
        (tr - t.max(rt)).max(0.0),
        (br - b.max(rt)).max(0.0),
        (bl - b.max(l)).max(0.0),
    ])
}

/// The paint of a node with no state applied: its own style.
pub fn plain(_: usize, n: &FNode) -> StateStyle {
    n.style.paint_with(None)
}
