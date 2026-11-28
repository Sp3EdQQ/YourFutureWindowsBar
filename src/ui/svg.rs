//! `<Svg viewBox>` with `Path`, `Circle`, `SvgRect`, `Line`, `Polyline`, `Polygon` and the
//! attributes the original sets (fill, stroke, stroke-width, -linecap, -linejoin, -opacity,
//! -dasharray). Path data is parsed once into absolute segments; the renderer builds geometry.

use super::color::{Color, IntoColor};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Quad(f32, f32, f32, f32),
    /// rx, ry, x-axis rotation (deg), large arc, sweep, end x, end y.
    Arc(f32, f32, f32, bool, bool, f32, f32),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

/// Fill and stroke of one shape. SVG's defaults: fill black, no stroke, width 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub fill: Option<Color>,
    pub stroke: Option<Color>,
    pub stroke_width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub dash: Vec<f32>,
    /// A linear gradient fill in user space (from, to, x1, y1, x2, y2), over `fill`.
    pub gradient: Option<(Color, Color, [f32; 4])>,
}

impl Default for Paint {
    fn default() -> Self {
        Paint {
            fill: Some(Color::BLACK),
            stroke: None,
            stroke_width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            dash: Vec::new(),
            gradient: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    Path(Vec<Seg>),
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rx: f32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    /// Polyline (open) or polygon (closed).
    Poly {
        points: Vec<(f32, f32)>,
        closed: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub geometry: Geometry,
    pub paint: Paint,
}

impl Shape {
    fn new(geometry: Geometry) -> Shape {
        Shape {
            geometry,
            paint: Paint::default(),
        }
    }
    /// `fill`: a colour, or `"none"`.
    pub fn fill(mut self, c: &str) -> Shape {
        self.paint.fill = if c == "none" { None } else { c.into_color() };
        self
    }
    pub fn stroke(mut self, c: &str) -> Shape {
        self.paint.stroke = if c == "none" { None } else { c.into_color() };
        self
    }
    pub fn stroke_width(mut self, w: f32) -> Shape {
        self.paint.stroke_width = w;
        self
    }
    pub fn fill_opacity(mut self, a: f32) -> Shape {
        self.paint.fill = self.paint.fill.map(|c| c.fade(a));
        self
    }
    pub fn stroke_opacity(mut self, a: f32) -> Shape {
        self.paint.stroke = self.paint.stroke.map(|c| c.fade(a));
        self
    }
    pub fn cap(mut self, cap: LineCap) -> Shape {
        self.paint.cap = cap;
        self
    }
    pub fn join(mut self, join: LineJoin) -> Shape {
        self.paint.join = join;
        self
    }
    /// `fill="url(#g)"` with `<linearGradient gradientUnits="userSpaceOnUse">` from `from` to `to`.
    pub fn fill_gradient(mut self, from: &str, to: &str, line: [f32; 4]) -> Shape {
        if let (Some(a), Some(b)) = (from.into_color(), to.into_color()) {
            self.paint.gradient = Some((a, b, line));
        }
        self
    }
    /// `stroke-dasharray="4 3"`.
    pub fn dash(mut self, pattern: &str) -> Shape {
        self.paint.dash = numbers(pattern);
        self
    }
}

/// `<Path d>`.
pub fn path(d: &str) -> Shape {
    Shape::new(Geometry::Path(parse_path(d)))
}
pub fn circle(cx: f32, cy: f32, r: f32) -> Shape {
    Shape::new(Geometry::Circle { cx, cy, r })
}
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Shape {
    Shape::new(Geometry::Rect { x, y, w, h, rx: 0.0 })
}
pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, rx: f32) -> Shape {
    Shape::new(Geometry::Rect { x, y, w, h, rx })
}
pub fn line(x1: f32, y1: f32, x2: f32, y2: f32) -> Shape {
    // A line has no area: SVG paints it only with a stroke.
    Shape::new(Geometry::Line { x1, y1, x2, y2 }).fill("none")
}
/// `<Polyline points="x,y x,y">`.
pub fn polyline(points: &str) -> Shape {
    Shape::new(Geometry::Poly {
        points: pairs(points),
        closed: false,
    })
}
pub fn polygon(points: &str) -> Shape {
    Shape::new(Geometry::Poly {
        points: pairs(points),
        closed: true,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Svg {
    /// min-x, min-y, width, height.
    pub view_box: [f32; 4],
    pub shapes: Vec<Shape>,
}

impl Svg {
    /// `viewBox="0 0 24 24"`.
    pub fn new(view_box: &str) -> Svg {
        let v = numbers(view_box);
        let get = |i: usize, d: f32| v.get(i).copied().unwrap_or(d);
        Svg {
            view_box: [get(0, 0.0), get(1, 0.0), get(2, 24.0), get(3, 24.0)],
            shapes: Vec::new(),
        }
    }
    pub fn with_box(view_box: [f32; 4]) -> Svg {
        Svg {
            view_box,
            shapes: Vec::new(),
        }
    }
    pub fn shape(mut self, s: impl Into<Option<Shape>>) -> Svg {
        if let Some(s) = s.into() {
            self.shapes.push(s);
        }
        self
    }
}

fn numbers(text: &str) -> Vec<f32> {
    let mut lexer = Lexer {
        s: text.as_bytes(),
        i: 0,
    };
    let mut out = Vec::new();
    while let Some(n) = lexer.number() {
        out.push(n);
    }
    out
}

fn pairs(text: &str) -> Vec<(f32, f32)> {
    numbers(text).as_chunks::<2>().0.iter().map(|[x, y]| (*x, *y)).collect()
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }

    /// The next command letter, if one is next.
    fn command(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c.is_ascii_alphabetic() && c != b'e' && c != b'E' {
            self.i += 1;
            return Some(c);
        }
        None
    }

    fn number(&mut self) -> Option<f32> {
        self.skip();
        let start = self.i;
        let s = self.s;
        let mut i = self.i;
        if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
            i += 1;
        }
        let mut digits = false;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
        if i < s.len() && s[i] == b'.' {
            i += 1;
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        if i < s.len() && (s[i] == b'e' || s[i] == b'E') {
            let mut j = i + 1;
            if j < s.len() && (s[j] == b'+' || s[j] == b'-') {
                j += 1;
            }
            if j < s.len() && s[j].is_ascii_digit() {
                while j < s.len() && s[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        self.i = i;
        std::str::from_utf8(&s[start..i]).ok()?.parse().ok()
    }

    /// An arc flag: a single 0 or 1, which may run into the next number ("a1 1 0 01.5 2").
    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c == b'0' || c == b'1' {
            self.i += 1;
            return Some(c == b'1');
        }
        None
    }
}

/// SVG path data → absolute segments (M L H V C S Q T A Z, upper and lower case). Stops at the
/// first error, keeping what parsed, as browsers do.
pub fn parse_path(d: &str) -> Vec<Seg> {
    let mut lx = Lexer { s: d.as_bytes(), i: 0 };
    let mut out = Vec::new();
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // Last control point, for S and T reflections.
    let mut last_cubic: Option<(f32, f32)> = None;
    let mut last_quad: Option<(f32, f32)> = None;
    let mut cmd = 0u8;
    loop {
        if let Some(c) = lx.command() {
            cmd = c;
        } else if cmd == 0 || lx.i >= lx.s.len() {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let before = lx.i;
        let ok = (|| -> Option<()> {
            match cmd.to_ascii_uppercase() {
                b'M' => {
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Move(nx, ny));
                    (x, y, sx, sy) = (nx, ny, nx, ny);
                    // Further pairs after a moveto are linetos.
                    cmd = if rel { b'l' } else { b'L' };
                    last_cubic = None;
                    last_quad = None;
                }
                b'L' => {
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Line(nx, ny));
                    (x, y) = (nx, ny);
                    last_cubic = None;
                    last_quad = None;
                }
                b'H' => {
                    let nx = lx.number()? + ox;
                    out.push(Seg::Line(nx, y));
                    x = nx;
                    last_cubic = None;
                    last_quad = None;
                }
                b'V' => {
                    let ny = lx.number()? + oy;
                    out.push(Seg::Line(x, ny));
                    y = ny;
                    last_cubic = None;
                    last_quad = None;
                }
                b'C' => {
                    let (x1, y1) = (lx.number()? + ox, lx.number()? + oy);
                    let (x2, y2) = (lx.number()? + ox, lx.number()? + oy);
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Cubic(x1, y1, x2, y2, nx, ny));
                    last_cubic = Some((x2, y2));
                    last_quad = None;
                    (x, y) = (nx, ny);
                }
                b'S' => {
                    let (x1, y1) = last_cubic.map_or((x, y), |(cx, cy)| (2.0 * x - cx, 2.0 * y - cy));
                    let (x2, y2) = (lx.number()? + ox, lx.number()? + oy);
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Cubic(x1, y1, x2, y2, nx, ny));
                    last_cubic = Some((x2, y2));
                    last_quad = None;
                    (x, y) = (nx, ny);
                }
                b'Q' => {
                    let (x1, y1) = (lx.number()? + ox, lx.number()? + oy);
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Quad(x1, y1, nx, ny));
                    last_quad = Some((x1, y1));
                    last_cubic = None;
                    (x, y) = (nx, ny);
                }
                b'T' => {
                    let (x1, y1) = last_quad.map_or((x, y), |(cx, cy)| (2.0 * x - cx, 2.0 * y - cy));
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Quad(x1, y1, nx, ny));
                    last_quad = Some((x1, y1));
                    last_cubic = None;
                    (x, y) = (nx, ny);
                }
                b'A' => {
                    let (rx, ry, rot) = (lx.number()?, lx.number()?, lx.number()?);
                    let (large, sweep) = (lx.flag()?, lx.flag()?);
                    let (nx, ny) = (lx.number()? + ox, lx.number()? + oy);
                    out.push(Seg::Arc(rx.abs(), ry.abs(), rot, large, sweep, nx, ny));
                    (x, y) = (nx, ny);
                    last_cubic = None;
                    last_quad = None;
                }
                b'Z' => {
                    out.push(Seg::Close);
                    (x, y) = (sx, sy);
                    last_cubic = None;
                    last_quad = None;
                    // Z takes no numbers; a number after it starts an implicit lineto? No: SVG
                    // requires a command after Z.
                    cmd = 0;
                }
                _ => return None,
            }
            Some(())
        })();
        if ok.is_none() || (lx.i == before && cmd != 0) {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_bolt() {
        let segs = parse_path("M13.5 2 4.5 13.5h6L9.5 22l10-12.5h-6.2L13.5 2Z");
        assert_eq!(segs[0], Seg::Move(13.5, 2.0));
        assert_eq!(segs[1], Seg::Line(4.5, 13.5));
        assert_eq!(segs[2], Seg::Line(10.5, 13.5));
        assert_eq!(segs[4], Seg::Line(19.5, 9.5));
        assert_eq!(*segs.last().unwrap(), Seg::Close);
    }

    #[test]
    fn parses_arcs_with_packed_flags() {
        let segs = parse_path("M 0 10 A 10 10 0 0 1 20 10 a5 5 0 01.5 2");
        assert_eq!(segs[1], Seg::Arc(10.0, 10.0, 0.0, false, true, 20.0, 10.0));
        assert_eq!(segs[2], Seg::Arc(5.0, 5.0, 0.0, false, true, 20.5, 12.0));
    }

    #[test]
    fn polyline_points_and_view_box() {
        assert_eq!(pairs("0,1 2,3"), vec![(0.0, 1.0), (2.0, 3.0)]);
        assert_eq!(Svg::new("0 0 24 24").view_box, [0.0, 0.0, 24.0, 24.0]);
    }
}
