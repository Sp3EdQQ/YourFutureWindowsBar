//! Text with DirectWrite, laid out as Tarve lays it out: CSS line boxes (`lineHeight` × size, the
//! glyphs centred in them with half leading), `white-space`, `text-overflow: ellipsis`,
//! `text-align`, letter spacing, tabular figures, and font-family lists ("Segoe Fluent Icons,
//! Segoe MDL2 Assets") resolved to the first installed family. `system-ui` is Segoe UI.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE, DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, IDWriteFactory5,
    IDWriteFontCollection, IDWriteTextFormat, IDWriteTextLayout, IDWriteTextLayout1,
};
use windows::core::{Interface, PCWSTR, w};

use super::d2d::dwrite;
use super::style::{TextAlign, TextTransform, WhiteSpace};
use crate::native::wide::encode_wide;

/// Resolved (inherited) text settings of one `Text` element.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    /// A line through the text.
    pub strike: bool,
    /// Multiple of the font size (CSS unitless line-height).
    pub line_height: f32,
    pub letter_spacing: f32,
    pub align: TextAlign,
    pub white_space: WhiteSpace,
    pub ellipsis: bool,
    pub transform: TextTransform,
    pub tabular: bool,
}

impl Default for TextStyle {
    /// Tarve's theme font: system-ui 14 px, line height 1.5.
    fn default() -> Self {
        TextStyle {
            family: "system-ui".into(),
            size: 14.0,
            weight: 400,
            italic: false,
            strike: false,
            line_height: 1.5,
            letter_spacing: 0.0,
            align: TextAlign::Start,
            white_space: WhiteSpace::Normal,
            ellipsis: false,
            transform: TextTransform::None,
            tabular: false,
        }
    }
}

impl TextStyle {
    pub fn wraps(&self) -> bool {
        self.white_space != WhiteSpace::NoWrap
    }
}

#[derive(Clone, Copy)]
struct FontMetrics {
    /// Ascent and descent per px of font size.
    ascent: f32,
    descent: f32,
}

type FormatKey = (String, u32, u16, bool);

/// Everything a text layout depends on: the text, its style and the width it wraps in.
#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    text: String,
    family: String,
    size: u32,
    weight: u16,
    italic: bool,
    strike: bool,
    line_height: u32,
    letter_spacing: u32,
    align: u8,
    white_space: u8,
    ellipsis: bool,
    transform: u8,
    tabular: bool,
    max_width: u32,
}

impl LayoutKey {
    fn new(text: &str, s: &TextStyle, max_width: f32) -> LayoutKey {
        LayoutKey {
            text: text.to_string(),
            family: s.family.clone(),
            size: s.size.to_bits(),
            weight: s.weight,
            italic: s.italic,
            strike: s.strike,
            line_height: s.line_height.to_bits(),
            letter_spacing: s.letter_spacing.to_bits(),
            align: s.align as u8,
            white_space: s.white_space as u8,
            ellipsis: s.ellipsis,
            transform: s.transform as u8,
            tabular: s.tabular,
            max_width: max_width.max(0.0).to_bits(),
        }
    }
}

/// Text layouts kept between frames: layout measures every text several times a frame and the
/// painter draws it again, and most of them are the same from one frame to the next.
const LAYOUTS_MAX: usize = 4096;

thread_local! {
    static LAYOUTS: RefCell<HashMap<LayoutKey, IDWriteTextLayout>> = RefCell::new(HashMap::new());
    static FAMILIES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static FORMATS: RefCell<HashMap<FormatKey, IDWriteTextFormat>> = RefCell::new(HashMap::new());
    static METRICS: RefCell<HashMap<(String, u16, bool), FontMetrics>> = RefCell::new(HashMap::new());
    static COLLECTION: RefCell<Option<IDWriteFontCollection>> = const { RefCell::new(None) };
    /// The family `system-ui` (the theme font) stands for: see `set_ui_font`.
    static UI_FONT: RefCell<String> = RefCell::new("Segoe UI".to_string());
    /// Bumped when texts measure differently from now on (another UI font, fonts dropped).
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Changes whenever the same text in the same style may measure differently than before: what
/// a layout kept between frames compares (`layout::LayoutCache`).
pub fn generation() -> u64 {
    GENERATION.with(|g| g.get())
}

fn new_generation() {
    GENERATION.with(|g| g.set(g.get() + 1));
}

/// Fonts the dock carries: Inter (SIL Open Font License 1.1, `assets/fonts/LICENSE.txt`), the
/// interface font of opentaskbar's look, in the four weights the interface uses.
const BUNDLED: [&[u8]; 4] = [
    include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/Inter-Bold.ttf"),
];

/// The family `system-ui` resolves to from now on ("Inter", "Segoe UI"); texts lay out again.
pub fn set_ui_font(family: &str) {
    let changed = UI_FONT.with(|f| {
        let mut f = f.borrow_mut();
        let changed = *f != family;
        *f = family.to_string();
        changed
    });
    if changed {
        FAMILIES.with(|f| f.borrow_mut().clear());
        LAYOUTS.with(|l| l.borrow_mut().clear());
        new_generation();
    }
}

/// The system's fonts and the bundled ones in one collection, so a bundled family is found like
/// an installed one and DirectWrite's fallback still reaches every system font (emoji, scripts
/// Inter lacks). The system collection alone where that cannot be built (before Windows 10 1703).
fn collection() -> Option<IDWriteFontCollection> {
    COLLECTION.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = with_bundled().or_else(|| {
                let mut out = None;
                unsafe {
                    let _ = dwrite().GetSystemFontCollection(&mut out, BOOL(0));
                }
                out
            });
        }
        c.clone()
    })
}

fn with_bundled() -> Option<IDWriteFontCollection> {
    unsafe {
        let factory = dwrite();
        let f5: IDWriteFactory5 = factory.cast().ok()?;
        let loader = f5.CreateInMemoryFontFileLoader().ok()?;
        factory.RegisterFontFileLoader(&loader).ok()?;
        let builder = f5.CreateFontSetBuilder().ok()?;
        builder.AddFontSet(&f5.GetSystemFontSet().ok()?).ok()?;
        for bytes in BUNDLED {
            // No owner: the loader keeps its own copy of the data.
            let file = loader
                .CreateInMemoryFontFileReference(&factory, bytes.as_ptr() as *const _, bytes.len() as u32, None)
                .ok()?;
            builder.AddFontFile(&file).ok()?;
        }
        let set = builder.CreateFontSet().ok()?;
        f5.CreateFontCollectionFromFontSet(&set).ok()?.cast().ok()
    }
}

fn family_index(name: &str) -> Option<u32> {
    let coll = collection()?;
    let wide = encode_wide(name);
    let (mut index, mut exists) = (0u32, BOOL(0));
    unsafe {
        coll.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists)
            .ok()?
    };
    exists.as_bool().then_some(index)
}

/// The first installed family of a CSS font-family list; `system-ui` and unknown lists give Segoe UI.
pub fn resolve_family(list: &str) -> String {
    FAMILIES.with(|f| {
        if let Some(found) = f.borrow().get(list) {
            return found.clone();
        }
        let ui_font = UI_FONT.with(|f| f.borrow().clone());
        let found = list
            .split(',')
            .map(|name| name.trim().trim_matches(['"', '\'']))
            .map(|name| match name {
                "system-ui" | "sans-serif" | "-apple-system" | "BlinkMacSystemFont" => ui_font.as_str(),
                "monospace" => "Consolas",
                "serif" => "Times New Roman",
                other => other,
            })
            .find(|name| family_index(name).is_some())
            .unwrap_or("Segoe UI")
            .to_string();
        f.borrow_mut().insert(list.to_string(), found.clone());
        found
    })
}

fn font_style(italic: bool) -> DWRITE_FONT_STYLE {
    if italic {
        DWRITE_FONT_STYLE_ITALIC
    } else {
        DWRITE_FONT_STYLE_NORMAL
    }
}

fn metrics(family: &str, weight: u16, italic: bool) -> FontMetrics {
    let key = (family.to_string(), weight, italic);
    if let Some(m) = METRICS.with(|m| m.borrow().get(&key).copied()) {
        return m;
    }
    let m = (|| unsafe {
        let coll = collection()?;
        let fam = coll.GetFontFamily(family_index(family)?).ok()?;
        let font = fam
            .GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT(weight as i32),
                DWRITE_FONT_STRETCH_NORMAL,
                font_style(italic),
            )
            .ok()?;
        let mut dm = DWRITE_FONT_METRICS::default();
        font.GetMetrics(&mut dm);
        let em = dm.designUnitsPerEm.max(1) as f32;
        Some(FontMetrics {
            ascent: dm.ascent as f32 / em,
            descent: dm.descent as f32 / em,
        })
    })()
    .unwrap_or(FontMetrics {
        ascent: 0.92,
        descent: 0.25,
    });
    METRICS.with(|c| c.borrow_mut().insert(key, m));
    m
}

fn format(style: &TextStyle, family: &str) -> windows::core::Result<IDWriteTextFormat> {
    let key = (family.to_string(), style.size.to_bits(), style.weight, style.italic);
    if let Some(f) = FORMATS.with(|f| f.borrow().get(&key).cloned()) {
        return Ok(f);
    }
    let wide = encode_wide(family);
    let fonts = collection();
    let f = unsafe {
        dwrite().CreateTextFormat(
            PCWSTR(wide.as_ptr()),
            fonts.as_ref(),
            DWRITE_FONT_WEIGHT(style.weight as i32),
            font_style(style.italic),
            DWRITE_FONT_STRETCH_NORMAL,
            style.size.max(0.5),
            w!(""),
        )?
    };
    FORMATS.with(|c| c.borrow_mut().insert(key, f.clone()));
    Ok(f)
}

/// Drops the cached formats, metrics and font collection.
pub fn release() {
    FORMATS.with(|f| f.borrow_mut().clear());
    LAYOUTS.with(|l| l.borrow_mut().clear());
    COLLECTION.with(|c| c.borrow_mut().take());
    new_generation();
}

/// `text-transform` applied to the content.
pub fn transformed(text: &str, t: TextTransform) -> String {
    match t {
        TextTransform::None => text.to_string(),
        TextTransform::Upper => text.to_uppercase(),
        TextTransform::Lower => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut start = true;
            for c in text.chars() {
                if start && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                    start = false;
                } else {
                    out.push(c);
                    start = c.is_whitespace();
                }
            }
            out
        }
    }
}

/// White space as CSS collapses it: runs of spaces and newlines become one space, except `pre`.
fn collapsed(text: &str, ws: WhiteSpace) -> String {
    if ws == WhiteSpace::Pre {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

/// A DirectWrite layout of `text` in a box `max_width` wide (`f32::MAX`: unbounded). Layouts are
/// kept (they are not changed once made), so the same text in the same style costs one layout.
pub fn layout(text: &str, style: &TextStyle, max_width: f32) -> windows::core::Result<IDWriteTextLayout> {
    let key = LayoutKey::new(text, style, max_width);
    if let Some(hit) = LAYOUTS.with(|l| l.borrow().get(&key).cloned()) {
        return Ok(hit);
    }
    let made = create_layout(text, style, max_width)?;
    LAYOUTS.with(|l| {
        let mut l = l.borrow_mut();
        // Texts that change (clocks, percentages) leave old entries behind: start over past the cap.
        if l.len() >= LAYOUTS_MAX {
            l.clear();
        }
        l.insert(key, made.clone());
    });
    Ok(made)
}

fn create_layout(text: &str, style: &TextStyle, max_width: f32) -> windows::core::Result<IDWriteTextLayout> {
    let family = resolve_family(&style.family);
    let fmt = format(style, &family)?;
    let content = collapsed(&transformed(text, style.transform), style.white_space);
    let units: Vec<u16> = content.encode_utf16().collect();
    let range = DWRITE_TEXT_RANGE {
        startPosition: 0,
        length: units.len() as u32,
    };
    unsafe {
        let layout = dwrite().CreateTextLayout(&units, &fmt, max_width.max(0.0), f32::MAX)?;
        layout.SetWordWrapping(if style.wraps() {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        })?;
        layout.SetTextAlignment(match style.align {
            TextAlign::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
        })?;
        // CSS line box: size × line-height, glyphs centred in it (half leading above and below).
        let m = metrics(&family, style.weight, style.italic);
        let line = style.size * style.line_height;
        let content_height = (m.ascent + m.descent) * style.size;
        let baseline = (line - content_height) / 2.0 + m.ascent * style.size;
        layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, baseline)?;
        if style.ellipsis && !style.wraps() && max_width < f32::MAX / 2.0 {
            let sign = dwrite().CreateEllipsisTrimmingSign(&fmt)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            layout.SetTrimming(&trimming, &sign)?;
        }
        if style.strike {
            layout.SetStrikethrough(true, range)?;
        }
        if style.tabular {
            let typo = dwrite().CreateTypography()?;
            typo.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            layout.SetTypography(&typo, range)?;
        }
        if style.letter_spacing != 0.0
            && let Ok(l1) = layout.cast::<IDWriteTextLayout1>()
        {
            l1.SetCharacterSpacing(0.0, style.letter_spacing, 0.0, range)?;
        }
        Ok(layout)
    }
}

/// Width and height of `text` in a box `max_width` wide: the widest line and the line boxes.
pub fn measure(text: &str, style: &TextStyle, max_width: f32) -> (f32, f32) {
    let Ok(layout) = layout(text, style, max_width) else {
        return (0.0, 0.0);
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return (0.0, 0.0);
    }
    let lines = m.lineCount.max(1) as f32;
    // Trailing spaces don't widen a box in CSS; a sub-pixel overhang must not wrap the last word.
    (m.width.ceil(), lines * style.size * style.line_height)
}

/// Where the glyphs of `text` laid out `max_width` wide may reach, from the layout's origin: its
/// box (`max_width` across, its line boxes down) widened by the glyphs' overhang (italics,
/// accents, a line longer than the box) and a quarter of the size under the last line, for
/// descenders below a tight line box. None if DirectWrite cannot tell.
pub fn ink(text: &str, style: &TextStyle, max_width: f32) -> Option<super::layout::Rect> {
    let layout = layout(text, style, max_width).ok()?;
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut m) }.ok()?;
    // Overhangs past the layout box's left, top and right edges (its height is unbounded, so
    // its bottom overhang tells nothing).
    let o = unsafe { layout.GetOverhangMetrics() }.ok()?;
    let lines = m.lineCount.max(1) as f32;
    let x0 = (-o.left).min(0.0);
    let y0 = (-o.top).min(0.0);
    let x1 = max_width + o.right.max(0.0);
    let y1 = lines * style.size * style.line_height + style.size * 0.25;
    [x0, y0, x1, y1]
        .iter()
        .all(|v| v.is_finite())
        .then_some(super::layout::Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        })
}

/// How far `text` advances on one line, trailing spaces included (a caret after it).
pub fn advance(text: &str, style: &TextStyle) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let style = TextStyle {
        white_space: WhiteSpace::Pre,
        ..style.clone()
    };
    let Ok(layout) = layout(text, &style, f32::MAX) else {
        return 0.0;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return 0.0;
    }
    m.widthIncludingTrailingWhitespace
}

/// The narrowest width the text fits in: its longest word (or all of it, without wrapping).
pub fn min_width(text: &str, style: &TextStyle) -> f32 {
    if !style.wraps() {
        return measure(text, style, f32::MAX).0;
    }
    layout(text, style, f32::MAX)
        .and_then(|l| unsafe { l.DetermineMinWidth() })
        .map(f32::ceil)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_space_and_transforms() {
        assert_eq!(collapsed("  a \n b  ", WhiteSpace::Normal), "a b");
        assert_eq!(collapsed(" a  b", WhiteSpace::Pre), " a  b");
        assert_eq!(transformed("ab cd", TextTransform::Capitalize), "Ab Cd");
        assert_eq!(transformed("ab", TextTransform::Upper), "AB");
    }

    #[test]
    fn measures_with_css_line_boxes() {
        let style = TextStyle {
            size: 12.0,
            line_height: 1.25,
            ..TextStyle::default()
        };
        let (w, h) = measure("12:45", &style, f32::MAX);
        assert!(w > 20.0 && w < 40.0, "width {w}");
        assert_eq!(h, 15.0);
        let narrow = measure("one two three", &style, 30.0);
        assert!(narrow.1 >= 45.0, "wrapped height {}", narrow.1);
        assert_eq!(resolve_family("Nope Font, Segoe UI"), "Segoe UI");
    }
}
