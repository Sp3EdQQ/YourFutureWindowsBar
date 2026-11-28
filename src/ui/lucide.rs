//! Lucide outline icons (lucide.dev, ISC licence), the `<Icon name>` of Tarve: the names the
//! gallery and the menus use, drawn on Lucide's 24 × 24 grid with round caps and joins in the
//! current colour. Unknown names draw nothing (an empty box of the icon's size).

use super::svg::{self as s, LineCap, LineJoin, Shape, Svg};
use super::{El, svg, view};

/// Lucide's flame, also filled as a streak's mark.
pub const FLAME: &str = "M8.5 14.5A2.5 2.5 0 0 0 11 12c0-1.38-.5-2-1-3-1.072-2.143-.224-4.054 2-6 .5 2.5 2 4.9 4 6.5 2 1.6 3 3.5 3 5.5a7 7 0 1 1-14 0c0-1.153.433-2.294 1-3a2.5 2.5 0 0 0 2.5 2.5z";

/// A Lucide icon's shapes (unstyled), by name.
pub fn shapes(name: &str) -> Option<Vec<Shape>> {
    let p = s::path;
    let v = match name {
        "x" => vec![p("M18 6 6 18"), p("m6 6 12 12")],
        "check" => vec![p("M20 6 9 17l-5-5")],
        "chevron-left" => vec![p("m15 18-6-6 6-6")],
        "chevron-right" => vec![p("m9 18 6-6-6-6")],
        "chevron-down" => vec![p("m6 9 6 6 6-6")],
        "chevron-up" => vec![p("m18 15-6-6-6 6")],
        "plus" => vec![p("M5 12h14"), p("M12 5v14")],
        "minus" => vec![p("M5 12h14")],
        "repeat" => vec![
            p("m17 2 4 4-4 4"),
            p("M3 11v-1a4 4 0 0 1 4-4h14"),
            p("m7 22-4-4 4-4"),
            p("M21 13v1a4 4 0 0 1-4 4H3"),
        ],
        "flame" => vec![p(FLAME)],
        "list-checks" => vec![
            p("m3 17 2 2 4-4"),
            p("m3 7 2 2 4-4"),
            p("M13 6h8"),
            p("M13 12h8"),
            p("M13 18h8"),
        ],
        "search" => vec![s::circle(11.0, 11.0, 8.0), p("m21 21-4.3-4.3")],
        "settings" => vec![
            p(
                "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z",
            ),
            s::circle(12.0, 12.0, 3.0),
        ],
        "sliders" | "sliders-horizontal" => vec![
            p("M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3"),
            p("M14 2v4M8 10v4M16 18v4"),
        ],
        "star" => vec![s::polygon(
            "12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2",
        )],
        "bell" => vec![
            p("M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"),
            p("M10.3 21a1.94 1.94 0 0 0 3.4 0"),
        ],
        "info" => vec![s::circle(12.0, 12.0, 10.0), p("M12 16v-4"), p("M12 8h.01")],
        "folder" => vec![p(
            "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z",
        )],
        "download" => vec![
            p("M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"),
            s::polyline("7 10 12 15 17 10"),
            s::line(12.0, 15.0, 12.0, 3.0),
        ],
        "play" => vec![s::polygon("6 3 20 12 6 21 6 3")],
        "pause" => vec![
            s::rounded_rect(14.0, 4.0, 4.0, 16.0, 1.0),
            s::rounded_rect(6.0, 4.0, 4.0, 16.0, 1.0),
        ],
        "skip-forward" => vec![s::polygon("5 4 15 12 5 20 5 4"), s::line(19.0, 5.0, 19.0, 19.0)],
        "skip-back" => vec![s::polygon("19 20 9 12 19 4 19 20"), s::line(5.0, 19.0, 5.0, 5.0)],
        "trash" => vec![
            p("M3 6h18"),
            p("M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"),
            p("M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"),
        ],
        "trash-2" => vec![
            p("M3 6h18"),
            p("M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"),
            p("M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"),
            s::line(10.0, 11.0, 10.0, 17.0),
            s::line(14.0, 11.0, 14.0, 17.0),
        ],
        "refresh-cw" => vec![
            p("M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"),
            p("M21 3v5h-5"),
            p("M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"),
            p("M8 16H3v5"),
        ],
        "external-link" => vec![
            p("M15 3h6v6"),
            p("M10 14 21 3"),
            p("M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"),
        ],
        "copy" => vec![
            s::rounded_rect(8.0, 8.0, 14.0, 14.0, 2.0),
            p("M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"),
        ],
        "eye" => vec![
            p("M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"),
            s::circle(12.0, 12.0, 3.0),
        ],
        "pin" => vec![
            s::line(12.0, 17.0, 12.0, 22.0),
            p(
                "M5 17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1v4.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24Z",
            ),
        ],
        "calendar" => vec![
            s::rounded_rect(3.0, 4.0, 18.0, 18.0, 2.0),
            s::line(16.0, 2.0, 16.0, 6.0),
            s::line(8.0, 2.0, 8.0, 6.0),
            s::line(3.0, 10.0, 21.0, 10.0),
        ],
        "clock" => vec![s::circle(12.0, 12.0, 10.0), s::polyline("12 6 12 12 16 14")],
        "layout-grid" | "grid" => vec![
            s::rounded_rect(3.0, 3.0, 7.0, 7.0, 1.0),
            s::rounded_rect(14.0, 3.0, 7.0, 7.0, 1.0),
            s::rounded_rect(14.0, 14.0, 7.0, 7.0, 1.0),
            s::rounded_rect(3.0, 14.0, 7.0, 7.0, 1.0),
        ],
        "grip-vertical" => vec![
            s::circle(9.0, 12.0, 1.0),
            s::circle(9.0, 5.0, 1.0),
            s::circle(9.0, 19.0, 1.0),
            s::circle(15.0, 12.0, 1.0),
            s::circle(15.0, 5.0, 1.0),
            s::circle(15.0, 19.0, 1.0),
        ],
        "monitor" => vec![
            s::rounded_rect(2.0, 3.0, 20.0, 14.0, 2.0),
            s::line(8.0, 21.0, 16.0, 21.0),
            s::line(12.0, 17.0, 12.0, 21.0),
        ],
        "power" => vec![p("M12 2v10"), p("M18.4 6.6a9 9 0 1 1-12.77.04")],
        "log-out" => vec![
            p("M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"),
            s::polyline("16 17 21 12 16 7"),
            s::line(21.0, 12.0, 9.0, 12.0),
        ],
        "arrow-up" => vec![p("m5 12 7-7 7 7"), p("M12 19V5")],
        "arrow-down" => vec![p("M12 5v14"), p("m19 12-7 7-7-7")],
        "arrow-left" => vec![p("m12 19-7-7 7-7"), p("M19 12H5")],
        "arrow-right" => vec![p("M5 12h14"), p("m12 5 7 7-7 7")],
        "circle" => vec![s::circle(12.0, 12.0, 10.0)],
        "alert-circle" | "circle-alert" => vec![
            s::circle(12.0, 12.0, 10.0),
            s::line(12.0, 8.0, 12.0, 12.0),
            s::line(12.0, 16.0, 12.01, 16.0),
        ],
        "image" => vec![
            s::rounded_rect(3.0, 3.0, 18.0, 18.0, 2.0),
            s::circle(9.0, 9.0, 2.0),
            p("m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"),
        ],
        "file" => vec![
            p("M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"),
            p("M14 2v4a2 2 0 0 0 2 2h4"),
        ],
        "volume-2" => vec![
            s::polygon("11 5 6 9 2 9 2 15 6 15 11 19 11 5"),
            p("M15.54 8.46a5 5 0 0 1 0 7.07"),
            p("M19.07 4.93a10 10 0 0 1 0 14.14"),
        ],
        "sun" => vec![
            s::circle(12.0, 12.0, 4.0),
            p("M12 2v2"),
            p("M12 20v2"),
            p("m4.93 4.93 1.41 1.41"),
            p("m17.66 17.66 1.41 1.41"),
            p("M2 12h2"),
            p("M20 12h2"),
            p("m6.34 17.66-1.41 1.41"),
            p("m19.07 4.93-1.41 1.41"),
        ],
        "moon" => vec![p("M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z")],
        "palette" => vec![
            s::circle(13.5, 6.5, 0.5),
            s::circle(17.5, 10.5, 0.5),
            s::circle(8.5, 7.5, 0.5),
            s::circle(6.5, 12.5, 0.5),
            p(
                "M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z",
            ),
        ],
        "link" => vec![
            p("M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"),
            p("M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"),
        ],
        "more-horizontal" | "ellipsis" => vec![
            s::circle(12.0, 12.0, 1.0),
            s::circle(19.0, 12.0, 1.0),
            s::circle(5.0, 12.0, 1.0),
        ],
        _ => return None,
    };
    Some(v)
}

/// Whether Lucide has an icon of this name here.
pub fn has(name: &str) -> bool {
    shapes(name).is_some()
}

/// `<Icon iconNode size color strokeWidth>`: outline shapes on the 24 × 24 grid, stroked.
pub fn icon_shapes(shapes: Vec<Shape>, size: f32, color: &str, stroke_width: f32) -> El {
    let mut svg_box = Svg::new("0 0 24 24");
    for shape in shapes {
        svg_box = svg_box.shape(
            shape
                .fill("none")
                .stroke(color)
                .stroke_width(stroke_width)
                .cap(LineCap::Round)
                .join(LineJoin::Round),
        );
    }
    svg(svg_box, size, size).s(|s| s.shrink(0))
}

/// `<Icon name size color strokeWidth>`.
pub fn icon(name: &str, size: f32, color: &str, stroke_width: f32) -> El {
    match shapes(name) {
        Some(v) => icon_shapes(v, size, color, stroke_width),
        None => view().s(|s| s.w(size).h(size).shrink(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_resolve() {
        for name in [
            "x",
            "settings",
            "chevron-left",
            "chevron-right",
            "check",
            "sliders",
            "grip-vertical",
        ] {
            assert!(has(name), "{name}");
        }
        assert!(!has("no-such-icon"));
    }
}
