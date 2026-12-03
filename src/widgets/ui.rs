//! Port of `src/widgets/ui.tsx`: the pieces every widget is built from.
//! The tiles carry their widget when dragged in the dock (dock::tile_drag_props).

use std::rc::Rc;

use crate::config::{self, GlowColor, HoverEffect};
use crate::services::taskbar_prefs::{self, Edge, dock_vertical};
use crate::theme::{COMPACT_PAD, device_px, hover_shade, ui};
use crate::ui::svg::{self as s, LineCap, LineJoin, Svg};
use crate::ui::{
    Align, Dir, Easing, El, Justify, Length, Prop, Shadow, Sides, StateStyle, Style, Tag, TextAlign, Transform,
    pressable, row, svg, text, view,
};
use crate::util::js_to_fixed;
use crate::widgets::full_form;

/// The hover tip of a tile: `id` unique in the dock, `lines` read while it shows.
#[derive(Clone)]
pub struct Tip {
    pub id: String,
    pub lines: Rc<dyn Fn() -> Vec<String>>,
}

/// The graphite card every dock widget sits on (the original's `<Tile>`). Its content is one row,
/// centred vertically, padded 10 px on both sides (8 on the left with `lead_round`).
///
/// With `on_click` it answers the pointer like a Windows 11 taskbar button: a lighter fill on
/// hover, a small press, the hand cursor. Without one it draws no hover at all.
#[derive(Default)]
pub struct Tile {
    pub width: Option<f32>,
    pub padding: Option<Sides>,
    pub lead_round: bool,
    pub background: Option<String>,
    pub gap: Option<f32>,
    pub on_click: Option<Rc<dyn Fn()>>,
    pub on_context_menu: Option<Rc<dyn Fn()>>,
    pub tip: Option<Tip>,
    /// The tile's node id when it has no tip (a flyout anchored on the whole tile).
    pub node_id: Option<String>,
    pub preview: bool,
    /// On a side edge: keeps everything the tile shows, stacked (the taskbar's own items).
    pub side_full: bool,
    /// The minimal tile's icon instead of the tile's first element.
    pub icon: Option<El>,
    /// The data under the minimal tile's icon.
    pub value: Option<String>,
    pub value_color: Option<String>,
    pub style: Option<Style>,
    pub children: Vec<El>,
}

impl Tile {
    pub fn new() -> Tile {
        Tile::default()
    }
    pub fn width(mut self, w: impl crate::ui::Num) -> Tile {
        self.width = Some(w.f());
        self
    }
    pub fn padding(mut self, p: impl Into<Sides>) -> Tile {
        self.padding = Some(p.into());
        self
    }
    pub fn lead_round(mut self) -> Tile {
        self.lead_round = true;
        self
    }
    pub fn background(mut self, c: &str) -> Tile {
        self.background = Some(c.to_string());
        self
    }
    pub fn gap(mut self, g: impl crate::ui::Num) -> Tile {
        self.gap = Some(g.f());
        self
    }
    /// Names the tile's node (a flyout's anchor); a tip's id takes its place when it has one.
    pub fn node_id(mut self, id: &str) -> Tile {
        self.node_id = Some(id.to_string());
        self
    }
    pub fn on_click(mut self, f: impl Fn() + 'static) -> Tile {
        self.on_click = Some(Rc::new(f));
        self
    }
    pub fn on_context_menu(mut self, f: impl Fn() + 'static) -> Tile {
        self.on_context_menu = Some(Rc::new(f));
        self
    }
    pub fn tip(mut self, id: &str, lines: impl Fn() -> Vec<String> + 'static) -> Tile {
        self.tip = Some(Tip {
            id: id.to_string(),
            lines: Rc::new(lines),
        });
        self
    }
    pub fn preview(mut self, p: bool) -> Tile {
        self.preview = p;
        self
    }
    pub fn side_full(mut self) -> Tile {
        self.side_full = true;
        self
    }
    pub fn icon(mut self, icon: El) -> Tile {
        self.icon = Some(icon);
        self
    }
    pub fn value(mut self, v: impl Into<String>, color: Option<&str>) -> Tile {
        self.value = Some(v.into());
        self.value_color = color.map(str::to_string);
        self
    }
    pub fn style(mut self, s: Style) -> Tile {
        self.style = Some(s);
        self
    }
    pub fn child(mut self, c: impl Into<Option<El>>) -> Tile {
        if let Some(c) = c.into() {
            self.children.push(c);
        }
        self
    }
    pub fn children(mut self, c: impl IntoIterator<Item = El>) -> Tile {
        self.children.extend(c);
        self
    }

    pub fn build(self) -> El {
        let joined = config::get(|c| c.join_widgets);
        // On a side edge the dock's own tiles take their compact form; previews and the peek keep the full one.
        let compact = compact_view(self.preview);
        let minimal = compact && !self.side_full;
        // A minimal tile's details are the peek; the peek itself shows no tips over it.
        let tip = if self.preview || minimal || full_form() {
            None
        } else {
            self.tip.clone()
        };
        // A minimal tile with its own icon sits on the dock's tile colour.
        let own_bg = if minimal && self.icon.is_some() {
            None
        } else {
            self.background.clone()
        };
        let transparent = "rgba(0,0,0,0)";
        let tile_bg = ui::tile::background();
        let tile_border = ui::tile::border();
        let style = if compact {
            compact_tile(
                own_bg.as_deref().unwrap_or(if joined { transparent } else { &tile_bg }),
                joined,
                minimal,
            )
        } else {
            let mut s = Style::new()
                .h(ui::tile::height())
                .radius(ui::tile::RADIUS)
                .bg(self
                    .background
                    .as_deref()
                    .unwrap_or(if joined { transparent } else { &tile_bg }))
                .border_width(if joined || tile_border.is_none() { 0 } else { 1 })
                .border_color(tile_border.as_deref().unwrap_or(transparent))
                .padding(
                    self.padding
                        .unwrap_or(Sides::x(ui::tile::INSET_SIDE as f32).left(if self.lead_round {
                            ui::tile::INSET_ROUND
                        } else {
                            ui::tile::INSET_SIDE
                        } as f32)),
                )
                .gap(self.gap.unwrap_or(8.0))
                .row()
                .align(Align::Center)
                .clip()
                // One line per text (inherited): a tile is a single row.
                .nowrap()
                .shrink(0);
            if let Some(w) = self.width {
                s = s.w(w);
            }
            s
        };
        // A widget's own sizes and padding are made for the row; the compact tile keeps its own.
        let own = if compact {
            self.style.map(without_box)
        } else {
            self.style
        };
        let children: Vec<El> = if minimal {
            match self.icon {
                Some(icon) => {
                    let mut col = view().s(|s| s.align(Align::Center).gap(3)).child(icon);
                    if let Some(v) = &self.value {
                        col = col.child(text(v.clone()).s(|s| {
                            s.font_size(11)
                                .weight(700)
                                .fg(self.value_color.as_deref().unwrap_or(ui::TEXT))
                                .tabular()
                                .line_height(1.0)
                        }));
                    }
                    vec![compact_tree(col)]
                }
                None => minimal_tree(self.children).into_iter().collect(),
            }
        } else if compact {
            self.children.into_iter().map(compact_tree).collect()
        } else {
            self.children
        };
        let node_id = self.node_id.clone();
        let with_tip = |el: El| match &tip {
            None if node_id.is_some() => el.id(node_id.clone().unwrap_or_default()),
            Some(t) => {
                let (enter, leave) = (t.id.clone(), t.id.clone());
                let (l1, l2) = (t.lines.clone(), t.lines.clone());
                el.id(t.id.clone())
                    .on_pointer_move(move |_| crate::menu::hover_tip(&enter, l1.clone(), true))
                    .on_pointer_leave(move || crate::menu::hover_tip(&leave, l2.clone(), false))
            }
            None => el,
        };
        if self.on_click.is_none() && self.on_context_menu.is_none() {
            let el = with_tip(view().style(style).children(children));
            return match own {
                Some(o) => el.style(o),
                None => el,
            };
        }
        let clickable = self.on_click.is_some();
        let hover_bg = match (&self.background, joined) {
            (Some(bg), _) => hover_shade(bg),
            (None, true) => ui::tile::HOVER_JOINED.to_string(),
            (None, false) => ui::tile::hover(),
        };
        let mut el = pressable();
        // In the dock the tile carries its widget when dragged, as the widget's slot does elsewhere.
        if !self.preview && !full_form() {
            el = crate::dock::tile_drag_props(el);
        }
        let mut el = el.style(style).s(|s| {
            let s = s
                .cursor(if clickable {
                    crate::ui::Cursor::Pointer
                } else {
                    crate::ui::Cursor::Default
                })
                .transition(Prop::Background, 140.0, Easing::EaseOut)
                .transition(Prop::Transform, 90.0, Easing::EaseOut);
            if clickable {
                s.hover(StateStyle::new().bg(hover_bg.as_str()))
                    .active(StateStyle::new().transform(Transform::scale(0.97)))
            } else {
                s
            }
        });
        if let Some(f) = self.on_click {
            el = el.on_click(move || {
                crate::menu::hide_tip();
                crate::menu::hide_peek();
                f();
            });
        }
        if let Some(f) = self.on_context_menu {
            el = el.on_context_menu(move |_| f());
        }
        let el = with_tip(el);
        // A widget's own hover/active (style) wins over the defaults above.
        let el = match own {
            Some(o) => el.style(o),
            None => el,
        };
        el.children(children)
    }
}

/// The compact tile of a dock on a side edge, as Windows draws its vertical taskbar.
fn compact_tile(background: &str, joined: bool, minimal: bool) -> Style {
    let w = compact_tile_width();
    let s = Style::new().w(w);
    let s = if minimal { s.h(w) } else { s.min_h(ui::tile::height()) };
    s.radius(ui::tile::RADIUS)
        .bg(background)
        .border_width(if joined || ui::tile::border().is_none() { 0 } else { 1 })
        .border_color(ui::tile::border().unwrap_or_else(|| "rgba(0,0,0,0)".to_string()))
        .padding(Sides::y(6.0).left(2.0).right(2.0))
        .gap(3)
        .column()
        .align(Align::Center)
        .justify(Justify::Center)
        .clip()
        .nowrap()
        .shrink(0)
}

/// The tile's content for the compact tile: Lines, Meter and Sparkline take their compact form;
/// rows become centred columns; a box wider than the tile narrows to it; text ends in an ellipsis
/// at the tile's edge and shrinks where it would not fit.
pub fn compact_tree(mut el: El) -> El {
    if let Some(alt) = el.alt.take() {
        return *alt;
    }
    el.children = std::mem::take(&mut el.children).into_iter().map(compact_tree).collect();
    let room = compact_width() as f32;
    match el.tag {
        Tag::Text => {
            let size = el.style.font_size.unwrap_or(13.0);
            let content = el.text_content().map(str::to_string);
            el.style = std::mem::take(&mut el.style)
                .max_w(room)
                .clip()
                .ellipsis()
                .nowrap()
                .text_align(TextAlign::Center);
            // Smaller type where the text would not fit the tile (~0.58 em per character), down to 8 px.
            let fit = content.map_or(size, |t| (room / (t.chars().count().max(1) as f32 * 0.58)).floor());
            let capped = if size > 13.0 {
                size.min((room * 0.4).round()).max(13.0)
            } else {
                size
            };
            if capped.min(fit) != size {
                el.style.font_size = Some(capped.min(fit).max(8.0));
            }
        }
        Tag::Row | Tag::View | Tag::Pressable => {
            let is_row = el.tag == Tag::Row || el.style.direction == Some(Dir::Row);
            let wide = matches!(el.style.width, Some(Length::Px(w)) if w > room);
            if is_row {
                if el.tag == Tag::Row {
                    el.tag = Tag::View;
                }
                let gap = el.style.gap.unwrap_or(2.0).min(2.0);
                el.style = std::mem::take(&mut el.style).column().align(Align::Center).gap(gap);
            }
            if wide {
                el.style.width = Some(Length::Px(room));
            }
        }
        _ => {}
    }
    el
}

/// The minimal tile of a side-edge dock: its first element alone, in its compact form.
fn minimal_tree(children: Vec<El>) -> Option<El> {
    fn first(el: El) -> Option<El> {
        // A row lays things side by side (art, then title and artist): its first one is the
        // essential; a column (the time over the date) stays whole.
        let is_row = el.tag == Tag::Row
            || (matches!(el.tag, Tag::View | Tag::Pressable) && el.style.direction == Some(Dir::Row));
        if is_row && !el.children.is_empty() {
            let mut el = el;
            let kids = std::mem::take(&mut el.children);
            let inner = kids.into_iter().find_map(first)?;
            // A pressable row keeps its press around the one element.
            return Some(if el.tag == Tag::Pressable {
                el.child(inner)
            } else {
                inner
            });
        }
        Some(el)
    }
    children.into_iter().find_map(first).map(compact_tree)
}

/// A widget's style without the box it sets for the row (size, padding, direction, gap).
fn without_box(mut s: Style) -> Style {
    s.width = None;
    s.height = None;
    s.min_width = None;
    s.padding = None;
    s.direction = None;
    s.gap = None;
    s
}

/// A calendar's mark for the minimal tile: the weekday over the day of the month.
pub fn day_mark(now_ms: f64) -> El {
    let t = crate::services::clock::local::local_time(now_ms);
    let weekday = crate::native::locale_format::format_date_picture(now_ms, "ddd")
        .trim_end_matches('.')
        .to_string();
    view()
        .s(|s| s.align(Align::Center).gap(0))
        .child(text(weekday).s(|s| {
            s.font_size(9)
                .weight(700)
                .fg(ui::DANGER)
                .line_height(1.1)
                .text_transform(crate::ui::TextTransform::Upper)
        }))
        .child(text(t.wDay.to_string()).s(|s| s.font_size(16).weight(700).fg(ui::TEXT).tabular().line_height(1.1)))
}

/// Whether a widget draws its compact form: in the dock (not a preview) on a side edge.
pub fn compact_view(preview: bool) -> bool {
    !preview && !full_form() && dock_vertical()
}

/// A compact tile's width: the side-edge bar less 3 px each side.
pub fn compact_tile_width() -> f64 {
    ui::dock::height() - 2.0 * COMPACT_PAD
}

/// Room inside a compact tile, for text, meters and charts.
pub fn compact_width() -> f64 {
    compact_tile_width() - 6.0
}

/// A slot's box from its length along the dock and its thickness across it.
pub fn axis_box(along: f32, across: f32) -> (f32, f32) {
    if dock_vertical() {
        (across, along)
    } else {
        (along, across)
    }
}

/// Two text lines of a metric (label above value, or the reverse), on the bar's line metrics, with
/// tabular figures so numbers do not jitter. Its compact form is the value alone.
pub struct Lines {
    pub label: String,
    pub value: String,
    pub value_color: Option<String>,
    pub label_color: Option<String>,
    pub value_first: bool,
    pub align: Align,
    pub width: Option<f32>,
    pub flex: Option<f32>,
}

impl Lines {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Lines {
        Lines {
            label: label.into(),
            value: value.into(),
            value_color: None,
            label_color: None,
            value_first: false,
            align: Align::Start,
            width: None,
            flex: None,
        }
    }
    pub fn value_color(mut self, c: &str) -> Lines {
        self.value_color = Some(c.into());
        self
    }
    pub fn label_color(mut self, c: &str) -> Lines {
        self.label_color = Some(c.into());
        self
    }
    pub fn value_first(mut self) -> Lines {
        self.value_first = true;
        self
    }
    pub fn align(mut self, a: Align) -> Lines {
        self.align = a;
        self
    }
    pub fn width(mut self, w: f32) -> Lines {
        self.width = Some(w);
        self
    }
    pub fn flex(mut self, f: f32) -> Lines {
        self.flex = Some(f);
        self
    }
    pub fn build(self) -> El {
        let l = ui::tile::lines();
        let vc = self.value_color.clone().unwrap_or_else(|| ui::TEXT.into());
        let value = |v: &str| {
            text(v.to_string()).s(|s| {
                s.font_size(l.primary)
                    .weight(650)
                    .fg(vc.as_str())
                    .tabular()
                    .line_height(l.line_height)
            })
        };
        let compact = text(self.value.clone()).s(|s| {
            s.font_size(l.secondary)
                .weight(650)
                .fg(vc.as_str())
                .tabular()
                .line_height(l.line_height)
        });
        let label = text(self.label.clone()).s(|s| {
            s.font_size(l.secondary)
                .weight(500)
                .fg(self.label_color.as_deref().unwrap_or(ui::MUTED))
                .tabular()
                .line_height(l.line_height)
        });
        let v = value(&self.value);
        let (a, b) = if self.value_first { (v, label) } else { (label, v) };
        view()
            .s(|s| {
                let s = s
                    .column()
                    .gap(l.gap)
                    .justify(Justify::Center)
                    .align(self.align)
                    .min_w(0)
                    .shrink(if self.width.is_some() { 0.0 } else { 1.0 });
                let s = match self.width {
                    Some(w) => s.w(w),
                    None => s,
                };
                match self.flex {
                    Some(f) => s.flex(f),
                    None => s,
                }
            })
            .child(a)
            .child(b)
            .compact_alt(compact)
    }
}

/// What a sparkline shows: its values, size and colour (as bits).
#[derive(PartialEq)]
struct SparkKey {
    values: Vec<u64>,
    size: [u32; 2],
    color: Option<[u32; 4]>,
}

thread_local! {
    /// The sparklines drawn lately: a chart's shapes are built (its path written out and parsed
    /// again) once, not on every frame of the window it is in.
    static SPARKLINES: std::cell::RefCell<Vec<(SparkKey, Rc<Svg>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn sparkline_svg(values: &[f64], width: f32, height: f32, color: &str) -> El {
    if values.len() < 2 {
        return view().s(|s| s.w(width).h(height));
    }
    let key = SparkKey {
        values: values.iter().map(|v| v.to_bits()).collect(),
        size: [width.to_bits(), height.to_bits()],
        color: crate::ui::color::Color::parse(color).map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits)),
    };
    let known = SPARKLINES.with(|c| c.borrow().iter().find(|(k, _)| *k == key).map(|(_, s)| s.clone()));
    let shape = known.unwrap_or_else(|| {
        let shape = Rc::new(sparkline_shapes(values, width, height, color));
        SPARKLINES.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= 16 {
                c.remove(0);
            }
            c.push((key, shape.clone()));
        });
        shape
    });
    crate::ui::svg_shared(shape, width, height)
}

fn sparkline_shapes(values: &[f64], width: f32, height: f32, color: &str) -> Svg {
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = if max - min == 0.0 { 1.0 } else { max - min };
    let pad = 3.0f64;
    let (w, h) = (width as f64, height as f64);
    let pts: Vec<(f64, f64)> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                pad + (i as f64 / (values.len() - 1) as f64) * (w - pad * 2.0),
                pad + (1.0 - (v - min) / span) * (h - pad * 2.0),
            )
        })
        .collect();
    let last = *pts.last().unwrap_or(&(0.0, 0.0));
    let line = pts
        .iter()
        .map(|(x, y)| format!("{},{}", js_to_fixed(*x, 1), js_to_fixed(*y, 1)))
        .collect::<Vec<_>>()
        .join(" ");
    let area = format!(
        "M {} {h} L {} L {} {h} Z",
        pts[0].0,
        pts.iter()
            .map(|(x, y)| format!("{} {}", js_to_fixed(*x, 1), js_to_fixed(*y, 1)))
            .collect::<Vec<_>>()
            .join(" L "),
        last.0
    );
    Svg::with_box([0.0, 0.0, width, height])
        .shape(s::path(&area).fill(color).fill_opacity(0.14).stroke("none"))
        .shape(
            s::polyline(&line)
                .fill("none")
                .stroke(color)
                .stroke_width(1.8)
                .join(LineJoin::Round)
                .cap(LineCap::Round),
        )
        .shape(s::circle(last.0 as f32, last.1 as f32, 2.6).fill(color).stroke("none"))
}

/// A line chart scaled into width × height with a dot on the latest value.
pub fn sparkline(values: &[f64], width: f32, height: f32, color: &str) -> El {
    let compact_w = width.min(compact_width() as f32);
    sparkline_svg(values, width, height, color).compact_alt(sparkline_svg(values, compact_w, height, color))
}

fn meter_el(value: f64, width: f32, color: &str, h: f32) -> El {
    let fill = value.clamp(0.0, 1.0) as f32 * width;
    view()
        .s(|s| s.w(width).h(h).radius(h / 2.0).bg(ui::TRACK).clip().shrink(0))
        .child(view().s(|s| {
            s.w(fill.max(h))
                .h(h)
                .radius(h / 2.0)
                .bg(color)
                .transition(Prop::Width, 400.0, Easing::EaseOut)
        }))
}

/// A thin rounded progress track.
pub fn meter(value: f64, width: f32, color: Option<&str>, height: Option<f32>) -> El {
    let h = height.unwrap_or(5.0);
    let c = color.unwrap_or(ui::GREEN);
    meter_el(value, width, c, h).compact_alt(meter_el(value, width.min(compact_width() as f32), c, h))
}

/// Round icon button used by media controls.
pub fn round_button(size: Option<f32>, background: Option<&str>, on_click: impl Fn() + 'static, child: El) -> El {
    let size = size.unwrap_or(ui::tile::control() as f32);
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.w(size)
                .h(size)
                .radius(size / 2.0)
                .bg(background.unwrap_or("rgba(var(--ink),0.1)"))
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .shrink(0)
                .hover(StateStyle::new().transform(Transform::scale(1.06)))
                .active(StateStyle::new().transform(Transform::scale(0.92)))
        })
        .child(child)
}

/// The media glyphs.
pub mod glyphs {
    use super::*;

    pub fn play(size: f32, color: &str) -> El {
        svg(
            Svg::new("0 0 24 24").shape(
                s::path("M8 5.5v13a1 1 0 0 0 1.5.86l10.6-6.5a1 1 0 0 0 0-1.72L9.5 4.64A1 1 0 0 0 8 5.5Z")
                    .fill(color)
                    .stroke("none"),
            ),
            size,
            size,
        )
    }
    pub fn pause(size: f32, color: &str) -> El {
        svg(
            Svg::new("0 0 24 24")
                .shape(s::rounded_rect(6.0, 5.0, 4.0, 14.0, 1.2).fill(color).stroke("none"))
                .shape(s::rounded_rect(14.0, 5.0, 4.0, 14.0, 1.2).fill(color).stroke("none")),
            size,
            size,
        )
    }
    pub fn next(size: f32, color: &str) -> El {
        svg(
            Svg::new("0 0 24 24")
                .shape(
                    s::path("M5 6.2v11.6a.8.8 0 0 0 1.2.7l8.6-5.8a.8.8 0 0 0 0-1.4L6.2 5.5a.8.8 0 0 0-1.2.7Z")
                        .fill(color)
                        .stroke("none"),
                )
                .shape(s::rounded_rect(16.5, 5.5, 2.6, 13.0, 1.0).fill(color).stroke("none")),
            size,
            size,
        )
    }
    pub fn previous(size: f32, color: &str) -> El {
        svg(
            Svg::new("0 0 24 24")
                .shape(
                    s::path("M19 6.2v11.6a.8.8 0 0 1-1.2.7L9.2 12.7a.8.8 0 0 1 0-1.4l8.6-5.8a.8.8 0 0 1 1.2.7Z")
                        .fill(color)
                        .stroke("none"),
                )
                .shape(s::rounded_rect(4.9, 5.5, 2.6, 13.0, 1.0).fill(color).stroke("none")),
            size,
            size,
        )
    }
}

/// Four rounded squares, silver on graphite; with `gradient` one gradient runs across all four
/// (top-left to bottom-right), as on the Windows 11 Start button.
pub fn windows_logo(size: f32, color: Option<&str>, gradient: Option<(&str, &str)>) -> El {
    let q = size * 0.44;
    let g = size - q * 2.0;
    let fill = color.unwrap_or("#e9e9ee");
    let square = |x: f32, y: f32| {
        let r = s::rounded_rect(x, y, q, q, size * 0.05).stroke("none");
        match gradient {
            Some((from, to)) => r.fill(from).fill_gradient(from, to, [0.0, 0.0, size, size]),
            None => r.fill(fill),
        }
    };
    let logo = Svg::with_box([0.0, 0.0, size, size])
        .shape(square(0.0, 0.0))
        .shape(square(q + g, 0.0))
        .shape(square(0.0, q + g))
        .shape(square(q + g, q + g));
    svg(logo, size, size)
}

pub fn dot(color: &str, size: Option<f32>, width: Option<f32>) -> El {
    let size = size.unwrap_or(4.0);
    view().s(|s| {
        s.w(width.unwrap_or(size))
            .h(size)
            .radius(size / 2.0)
            .bg(color)
            .transition(Prop::Width, 180.0, Easing::EaseOut)
    })
}

pub fn spacer() -> El {
    row().s(|s| s.flex(1))
}

pub const HOVER_EFFECTS: [(HoverEffect, &str); 6] = [
    (HoverEffect::Zoom, "Powiększenie"),
    (HoverEffect::Macos, "macOS"),
    (HoverEffect::Lift, "Uniesienie"),
    (HoverEffect::Glow, "Poświata"),
    (HoverEffect::Highlight, "Podświetlenie Windows"),
    (HoverEffect::None, "Brak"),
];

pub const GLOW_COLORS: [(GlowColor, &str, Option<&str>); 6] = [
    (GlowColor::Accent, "Kolor akcentu Windows", None),
    (GlowColor::White, "Biały", Some("#ffffff")),
    (GlowColor::Blue, "Niebieski", Some("#0a84ff")),
    (GlowColor::Purple, "Fioletowy", Some("#bf5af2")),
    (GlowColor::Green, "Zielony", Some("#30d158")),
    (GlowColor::Orange, "Pomarańczowy", Some("#ff9f0a")),
];

pub fn glow_color() -> String {
    let chosen = config::get(|c| c.glow_color);
    GLOW_COLORS
        .iter()
        .find(|(g, _, _)| *g == chosen)
        .and_then(|(_, _, c)| c.map(str::to_string))
        .unwrap_or_else(|| taskbar_prefs::with(|p| p.accent.clone()))
}

/// Two-digit hex alpha for 0..1.
fn alpha(a: f64) -> String {
    format!("{:02x}", crate::util::js_round(a.clamp(0.0, 1.0) * 255.0) as u8)
}

/// The taskbar's buttons answer over the bar's whole height (Fitts's law): this transparent child
/// reaches from the bar's top to its bottom edge and takes the same press, right-click and hover.
/// Place it as the button's first child (`relative` button); `height` is the button's own height.
pub fn hit_reach(
    height: f32,
    on_click: Option<Rc<dyn Fn()>>,
    on_context_menu: Option<Rc<dyn Fn()>>,
    on_hover: Option<Rc<dyn Fn(bool)>>,
) -> Option<El> {
    let reach = ((ui::dock::height() as f32 - height) / 2.0).max(0.0);
    if reach == 0.0 {
        return None;
    }
    let mut el = pressable().s(|s| {
        let s = s.absolute().cursor(crate::ui::Cursor::Pointer).radius(0);
        if dock_vertical() {
            s.left(-reach).right(-reach).top(0).bottom(0)
        } else {
            s.top(-reach).bottom(-reach).left(0).right(0)
        }
    });
    if let Some(f) = on_click {
        el = el.on_click(move || f());
    }
    if let Some(f) = on_context_menu {
        el = el.on_context_menu(move |_| f());
    }
    if let Some(f) = on_hover {
        el = el.on_hover(move |h| f(h));
    }
    Some(el)
}

/// The Windows 11 taskbar button's hover: a faint plate with a hairline edge, faded in, drawn as
/// its own node behind the icon and shown while the button (a `group`) is hovered.
pub fn windows_hover_plate() -> Style {
    let (k, ms) = config::get(|c| {
        (
            (c.hover_intensity / 100.0).clamp(0.25, 2.0),
            c.hover_speed.clamp(0.0, 600.0),
        )
    });
    let white = |a: f64| format!("rgba(var(--ink),{})", js_to_fixed((a * k).min(0.3), 3));
    Style::new()
        .bg("rgba(var(--ink),0)")
        .border_width(1)
        .border_color("rgba(var(--ink),0)")
        .transition(Prop::Background, ms as f32, Easing::EaseOut)
        .transition(Prop::BorderColor, ms as f32, Easing::EaseOut)
        .group_hover(
            StateStyle::new()
                .bg(white(0.06).as_str())
                .border_color(white(0.04).as_str()),
        )
}

/// The hover effect in use: focus mode keeps the dock still, so the moving effects give way to
/// the Windows plate.
pub fn hover_effect() -> HoverEffect {
    config::get(|c| {
        if c.focus_mode && c.hover_effect != HoverEffect::None {
            HoverEffect::Highlight
        } else {
            c.hover_effect
        }
    })
}

/// "highlight" draws the Windows 11 plate: buttons that have one (apps, Start) draw it themselves.
pub fn windows_highlight() -> bool {
    hover_effect() == HoverEffect::Highlight
}

/// The hover and press styles of a dock icon (apps, Start, tray), after the hover effect: zoom
/// grows the icon a little, lift raises it, glow lights it in the accent colour, highlight only
/// tints its slot. `magnified`: the icon sits in a magnifying row, which draws "macos" itself.
pub fn icon_hover(magnified: bool, plate: bool) -> Style {
    let effect = hover_effect();
    let (k, ms, press) = config::get(|c| {
        (
            (c.hover_intensity / 100.0).clamp(0.25, 2.0),
            c.hover_speed.clamp(0.0, 600.0) as f32,
            c.press_effect && !c.focus_mode,
        )
    });
    let with_transition = |s: Style| {
        s.transition(Prop::Transform, ms, Easing::EaseOut)
            .transition(Prop::Background, ms, Easing::EaseOut)
            .transition(Prop::BoxShadow, (ms * 1.2).round(), Easing::EaseOut)
    };
    let active = |s: Style| {
        if press {
            s.active(StateStyle::new().transform(Transform::scale(0.9)))
        } else {
            s
        }
    };
    let px = |n: f64| ((n * k * 10.0).round() / 10.0) as f32;
    // Away from the screen edge the bar sits on (the dock's, or the second bar's).
    let inward = |n: f32| match crate::dock::view::render_edge() {
        Edge::Bottom => Transform::translate(0.0, -n),
        Edge::Top => Transform::translate(0.0, n),
        Edge::Left => Transform::translate(n, 0.0),
        Edge::Right => Transform::translate(-n, 0.0),
    };
    if effect == HoverEffect::Macos && magnified {
        return active(Style::new());
    }
    if effect == HoverEffect::Highlight && plate {
        return active(Style::new());
    }
    match effect {
        HoverEffect::Macos | HoverEffect::Zoom => {
            let scale = js_to_fixed(1.0 + 0.14 * k, 3).parse::<f32>().unwrap_or(1.14);
            let t = inward(px(2.0));
            active(
                with_transition(Style::new()).hover(StateStyle::new().transform(Transform {
                    scale_x: scale,
                    scale_y: scale,
                    ..t
                })),
            )
        }
        // One plate rising with the icon. No drop shadow: over the glass bar a black shadow
        // reads as a second, darker plate around the first.
        HoverEffect::Lift => active(
            with_transition(Style::new()).hover(
                StateStyle::new()
                    .transform(inward(px(4.0)))
                    .bg(format!("rgba(var(--ink),{})", js_to_fixed(0.05 * k, 3)).as_str()),
            ),
        ),
        HoverEffect::Glow => active(
            with_transition(Style::new()).hover(
                StateStyle::new()
                    .bg(format!("rgba(var(--ink),{})", js_to_fixed(0.08 * k.min(1.5), 3)).as_str())
                    .shadow(Shadow {
                        x: 0.0,
                        y: 0.0,
                        blur: px(16.0),
                        spread: -2.0,
                        color: crate::ui::color::Color::parse(&format!("{}{}", glow_color(), alpha(0.53 * k.min(1.8))))
                            .unwrap_or_default(),
                    }),
            ),
        ),
        HoverEffect::Highlight => {
            active(with_transition(Style::new()).radius(device_px(8.0, false)).hover(
                StateStyle::new().bg(format!("rgba(var(--ink),{})", js_to_fixed((0.06 * k).min(0.2), 3)).as_str()),
            ))
        }
        HoverEffect::None => active(Style::new()),
    }
}
