//! The UI engine: what `@tarve/core` gave the original, rebuilt natively.
//! `node` builds element trees, `layout` lays them out (Taffy), `render` paints them (Direct2D),
//! `text` shapes text (DirectWrite), `window` hosts trees in native windows (input, drag & drop,
//! keyboard focus, scrolling, portals), `anim` runs transitions and keyframes, `controls` and
//! `lucide` are Tarve's controls and icons, `file_drop` takes files from Explorer.

pub mod anim;
pub mod color;
pub mod controls;
pub mod d2d;
pub mod file_drop;
pub mod image;
pub mod layout;
pub mod lucide;
pub mod node;
pub mod render;
pub mod store;
pub mod style;
pub mod svg;
pub mod text;
pub mod window;

pub use node::*;
pub use style::*;

/// Releases the thread's DirectWrite/Direct2D/WIC objects while COM is still up (exit handlers
/// run it): released later, at process teardown, they can fault inside already-detached DLLs.
pub fn shutdown() {
    window::close_all();
    crate::native::win32::release();
    crate::native::shell_icon::release();
    text::release();
    d2d::release();
}
