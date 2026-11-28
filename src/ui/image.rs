//! Image sources: RGBA pixels in memory (app icons from the shell, album art, the app icon).
//! Tarve's `ImageRgbaSource`; the renderer turns them into Direct2D bitmaps, cached by id.

use std::sync::atomic::{AtomicU64, Ordering};

/// Straight-alpha RGBA, row-major, `width * height * 4` bytes.
#[derive(Debug)]
pub struct Pixels {
    /// Unique per image: the renderer's bitmap cache key.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Pixels {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        debug_assert_eq!(rgba.len(), (width * height * 4) as usize);
        Pixels {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            rgba,
        }
    }

    /// Premultiplied BGRA, what Direct2D takes.
    pub fn to_pbgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len());
        for px in self.rgba.as_chunks::<4>().0 {
            let [r, g, b, a] = *px;
            let pm = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
            out.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
        }
        out
    }
}
