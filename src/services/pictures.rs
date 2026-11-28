//! Image files decoded to pixels off the UI thread and kept by path and size, as Tarve decodes the
//! file of an `<Image src>`. PNG, JPEG, BMP, ICO, GIF and WebP go through WIC, SVG through
//! Direct2D (native/wic.rs).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::rt;
use crate::ui::image::Pixels;

/// Decoded pictures by path and size: None while decoding or when the file is no picture.
type Pictures = HashMap<(String, u32), Option<Rc<Pixels>>>;

thread_local! {
    /// Decoded pictures by path and size: None while decoding or when the file is no picture.
    static PICTURES: RefCell<Pictures> = RefCell::new(HashMap::new());
    static DECODING: RefCell<HashSet<(String, u32)>> = RefCell::new(HashSet::new());
}

/// An image file as pixels, no side above `max` px: decoded once off the UI thread (Tarve decodes
/// an `<Image src>` file the same way), None until it is ready; `ready` runs when it is.
pub fn picture(path: &str, max: u32, ready: impl FnOnce() + 'static) -> Option<Rc<Pixels>> {
    if path.is_empty() {
        return None;
    }
    let key = (path.to_string(), max);
    if let Some(hit) = PICTURES.with(|p| p.borrow().get(&key).cloned()) {
        return hit;
    }
    if !DECODING.with(|d| d.borrow_mut().insert(key.clone())) {
        return None;
    }
    let file = path.to_string();
    rt::spawn(
        move || crate::native::wic::decode_file(&file, max),
        move |rgba| {
            DECODING.with(|d| d.borrow_mut().remove(&key));
            let pixels = rgba.map(|p| Rc::new(Pixels::new(p.width, p.height, p.rgba)));
            PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                if p.len() > 128 {
                    p.clear();
                }
                p.insert(key, pixels);
            });
            ready();
        },
    );
    None
}
