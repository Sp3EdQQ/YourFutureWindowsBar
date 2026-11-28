//! Port of `src/services/icons.ts`: app icons, read once per pixel size (macOS magnification:
//! one load per size the animation passes through) and drawn 1:1.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::native::shell_icon::{Rgba, shell_icon_pixels, system_scale};
use crate::theme_packs::{Corner, Plate, PlateShape};
use crate::ui::image::Pixels;

thread_local! {
    /// None: the shell had no icon for it (remembered, so a render does not ask again).
    static CACHE: RefCell<HashMap<String, Option<Rc<Pixels>>>> = RefCell::new(HashMap::new());
}

/// Forgets the icons read so far (the theme's icon pack changed).
pub fn clear_cache() {
    CACHE.with(|c| c.borrow_mut().clear());
}

/// The icon of an exe, shortcut or shell:AppsFolder entry at `size` logical px, or None (the
/// caller draws its placeholder). The theme's icon pack wins: its image for the app, else the
/// app's own icon on the pack's fallback plate.
pub fn icon_for(exe: &str, size: f32) -> Option<Rc<Pixels>> {
    if exe.is_empty() {
        return None;
    }
    let px = (size as f64 * system_scale()).round().max(1.0) as u32;
    let key = format!("{}|{px}", exe.to_lowercase());
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let packed = crate::theme_packs::icon_override(exe)
        .and_then(|path| crate::native::wic::decode_file(&path.to_string_lossy(), px))
        .map(|p| square(p, px));
    let icon = match packed {
        Some(p) => Some(p),
        None => shell_icon_pixels(exe, px).map(|p| match crate::theme_packs::plate() {
            Some(plate) if !exe.starts_with('@') => on_plate(p, px, plate),
            _ => p,
        }),
    }
    .map(|p| Rc::new(Pixels::new(p.width, p.height, p.rgba)));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 1024 {
            c.clear();
        }
        c.insert(key, icon.clone());
    });
    icon
}

/// The icon `icon_for` has read already at this size, without reading it: None when it has not
/// been read, Some(None) when the shell had none.
pub fn cached_icon(exe: &str, size: f32) -> Option<Option<Rc<Pixels>>> {
    if exe.is_empty() {
        return Some(None);
    }
    let px = (size as f64 * system_scale()).round().max(1.0) as u32;
    let key = format!("{}|{px}", exe.to_lowercase());
    CACHE.with(|c| c.borrow().get(&key).cloned())
}

/// `p` centred on a transparent `size` × `size` square (pack images keep their own shape).
fn square(p: Rgba, size: u32) -> Rgba {
    if p.width == size && p.height == size {
        return p;
    }
    let mut out = vec![0u8; (size * size * 4) as usize];
    let (ox, oy) = ((size.saturating_sub(p.width)) / 2, (size.saturating_sub(p.height)) / 2);
    for y in 0..p.height.min(size) {
        for x in 0..p.width.min(size) {
            let s = ((y * p.width + x) * 4) as usize;
            let d = (((y + oy) * size + x + ox) * 4) as usize;
            out[d..d + 4].copy_from_slice(&p.rgba[s..s + 4]);
        }
    }
    Rgba {
        width: size,
        height: size,
        rgba: out,
    }
}

/// Whether (x, y) of a `size` square falls inside the plate's shape.
fn inside(plate: &Plate, size: f32, x: f32, y: f32) -> bool {
    let r = match plate.shape {
        PlateShape::Circle => size / 2.0,
        _ => plate.radius * size,
    };
    let square_corner = |c: Corner| match plate.shape {
        PlateShape::Leaf => c == plate.sharp,
        PlateShape::Petal => {
            let opposite = match plate.sharp {
                Corner::TopLeft => Corner::BottomRight,
                Corner::TopRight => Corner::BottomLeft,
                Corner::BottomLeft => Corner::TopRight,
                Corner::BottomRight => Corner::TopLeft,
            };
            c == plate.sharp || c == opposite
        }
        _ => false,
    };
    let (left, top) = (x < r, y < r);
    let (right, bottom) = (x > size - r, y > size - r);
    let corner = match (left, right, top, bottom) {
        (true, _, true, _) => Some((Corner::TopLeft, r, r)),
        (_, true, true, _) => Some((Corner::TopRight, size - r, r)),
        (true, _, _, true) => Some((Corner::BottomLeft, r, size - r)),
        (_, true, _, true) => Some((Corner::BottomRight, size - r, size - r)),
        _ => None,
    };
    match corner {
        Some((c, cx, cy)) if !square_corner(c) => (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
        _ => true,
    }
}

/// The app's icon at the plate's scale on the plate, as opentaskbar draws apps an icon pack has no
/// image for. The plate is the pack's colour, or a pale tint of the icon ("auto").
fn on_plate(icon: Rgba, size: u32, plate: Plate) -> Rgba {
    let n = size as usize;
    let bg = plate.background.map(|c| [c.r, c.g, c.b]).unwrap_or_else(|| {
        // The icon's average opaque colour, mixed 80% towards white.
        let (mut sum, mut count) = ([0f32; 3], 0f32);
        for px in icon.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 128) {
            for i in 0..3 {
                sum[i] += px[i] as f32 / 255.0;
            }
            count += 1.0;
        }
        let avg = if count > 0.0 { sum.map(|s| s / count) } else { [0.6; 3] };
        avg.map(|c| c + (1.0 - c) * 0.8)
    });
    let mut out = vec![0u8; n * n * 4];
    // Four samples per pixel: smooth edges.
    for y in 0..n {
        for x in 0..n {
            let mut cover = 0.0;
            for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                if inside(&plate, size as f32, x as f32 + dx, y as f32 + dy) {
                    cover += 0.25;
                }
            }
            let d = (y * n + x) * 4;
            out[d] = (bg[0] * 255.0) as u8;
            out[d + 1] = (bg[1] * 255.0) as u8;
            out[d + 2] = (bg[2] * 255.0) as u8;
            out[d + 3] = (cover * 255.0) as u8;
        }
    }
    // The icon, scaled down (nearest of 2×2 averaged) to its share of the plate and centred.
    let target = ((size as f32) * plate.scale).round().max(1.0) as usize;
    let off = (n - target.min(n)) / 2;
    let (iw, ih) = (icon.width as usize, icon.height as usize);
    for y in 0..target.min(n) {
        for x in 0..target.min(n) {
            let sx = (x * iw / target).min(iw - 1);
            let sy = (y * ih / target).min(ih - 1);
            let s = (sy * iw + sx) * 4;
            let a = icon.rgba[s + 3] as f32 / 255.0;
            let d = ((y + off) * n + x + off) * 4;
            for i in 0..3 {
                out[d + i] = (icon.rgba[s + i] as f32 * a + out[d + i] as f32 * (1.0 - a)) as u8;
            }
            out[d + 3] = out[d + 3].max(icon.rgba[s + 3]);
        }
    }
    Rgba {
        width: size,
        height: size,
        rgba: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plate_shapes() {
        let plate = |shape| Plate {
            shape,
            sharp: Corner::TopRight,
            radius: 0.5,
            background: None,
            scale: 0.64,
        };
        // A circle leaves its corners out; a leaf keeps its sharp corner square.
        assert!(!inside(&plate(PlateShape::Circle), 32.0, 0.5, 0.5));
        assert!(inside(&plate(PlateShape::Leaf), 32.0, 31.5, 0.5));
        assert!(!inside(&plate(PlateShape::Leaf), 32.0, 0.5, 0.5));
        // A petal keeps the sharp corner and the opposite one.
        assert!(inside(&plate(PlateShape::Petal), 32.0, 0.5, 31.5));
        assert!(inside(&plate(PlateShape::Rounded), 32.0, 16.0, 16.0));
        let icon = Rgba {
            width: 2,
            height: 2,
            rgba: vec![255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255],
        };
        let out = on_plate(icon, 32, plate(PlateShape::Rounded));
        assert_eq!((out.width, out.height), (32, 32));
        // The centre is the icon; a corner outside the round plate is clear.
        assert_eq!(&out.rgba[((16 * 32 + 16) * 4)..][..4], &[255, 0, 0, 255]);
        assert_eq!(out.rgba[3], 0);
    }
}
