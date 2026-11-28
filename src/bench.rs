//! `--dock-bench`: the dock's frame cost while the pointer sweeps over its icons with the macOS
//! effect, without a window and without moving the pointer: each phase's average and slowest time
//! over a few hundred frames, printed to stdout. Built into release too, where timings count.
//!
//! Each frame goes as a window's does: the view, the layout, the paint on a hardware Direct2D
//! target (as the window's swap chain is painted; the first versions painted into a WIC bitmap,
//! which Direct2D rasterizes on the CPU), then the elements' `onSize` callbacks. "re-renders" counts
//! what those callbacks asked for on top of the frame (`invalidate_all`): each one renders every
//! visible window again.
//!
//! `WINDOWSBAR_RS_BENCH_PNG=dir`: afterwards the dock is drawn with the pointer settled at a few
//! places along the row (and outside it) into `dir/bench-*.png`, to compare builds by their pixels.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::time::Instant;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, ID2D1DeviceContext,
    ID2D1RenderTarget,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::core::Interface;

use crate::ui::El;
use crate::ui::layout::Frame;
use crate::widgets::magnify::{RowId, bench_pointer};

#[derive(Default)]
struct Phase {
    samples: Vec<f64>,
}

impl Phase {
    fn add(&mut self, ms: f64) {
        self.samples.push(ms);
    }
    /// Average, median, 95th percentile and slowest, in ms.
    fn summary(&self) -> (f64, f64, f64, f64) {
        let mut s = self.samples.clone();
        if s.is_empty() {
            return (0.0, 0.0, 0.0, 0.0);
        }
        s.sort_by(f64::total_cmp);
        let at = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
        (
            s.iter().sum::<f64>() / s.len() as f64,
            at(0.5),
            at(0.95),
            s[s.len() - 1],
        )
    }
}

pub fn dock_bench(frames: usize) -> i32 {
    crate::theme::follow_look();
    crate::widgets::builtin::register_all();
    crate::dock::set_dock_ui(|u| u.shown = true);
    let (w, h, dpi) = (1640.0f32, 70.0f32, 120.0f32);
    crate::widgets::magnify::set_dock_room_screen(w);
    let view = || {
        crate::dock::view::dock_view(
            crate::native::dock_window::Bar::Main,
            std::rc::Rc::new(|_, _| {}),
            std::rc::Rc::new(|| {}),
        )
    };
    let _ = crate::ui::window::run_view(&view);
    // Widgets read their data on the loop first.
    crate::rt::set_timeout(1500, move || {
        let code = match run(&view, frames, w, h, dpi) {
            Ok(()) => 0,
            Err(e) => {
                println!("bench failed: {e}");
                1
            }
        };
        crate::rt::quit(code);
    });
    crate::rt::run()
}

/// A hardware Direct2D target in video memory, as a window's swap chain buffer is.
struct GpuTarget {
    dc: ID2D1DeviceContext,
    rt: ID2D1RenderTarget,
}

fn gpu_target(width: u32, height: u32, dpi: f32) -> windows::core::Result<GpuTarget> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let make = |kind, device: &mut Option<ID3D11Device>| {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                kind,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(device),
                None,
                None,
            )
        };
        if make(D3D_DRIVER_TYPE_HARDWARE, &mut device).is_err() {
            make(D3D_DRIVER_TYPE_WARP, &mut device)?;
        }
        let device = device.expect("D3D11 device");
        let dxgi: IDXGIDevice = device.cast()?;
        let dc = crate::ui::d2d::d2d()
            .CreateDevice(&dxgi)?
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let bitmap = dc.CreateBitmap(D2D_SIZE_U { width, height }, None, 0, &props)?;
        dc.SetTarget(&bitmap);
        dc.SetDpi(dpi, dpi);
        let rt = dc.cast()?;
        Ok(GpuTarget { dc, rt })
    }
}

/// The frame's `onSize` callbacks whose element changed size since the last frame, run after it
/// as the window runs them.
fn sizes_changed(frame: &Frame, sizes: &mut HashMap<u64, (f32, f32)>) {
    let mut calls = Vec::new();
    let mut seen = HashMap::new();
    for n in &frame.nodes {
        if let Some(cb) = &n.on.size {
            let size = (n.rect.w, n.rect.h);
            seen.insert(n.ident, size);
            if sizes.get(&n.ident) != Some(&size) {
                calls.push((cb.clone(), size));
            }
        }
    }
    *sizes = seen;
    for (cb, (w, h)) in calls {
        cb(w, h);
    }
}

fn run(view: &dyn Fn() -> El, frames: usize, w: f32, h: f32, dpi: f32) -> windows::core::Result<()> {
    use crate::ui::color::Color;
    use crate::ui::layout::{apply_scroll, build};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let scale = dpi / 96.0;
    let (pw, ph) = ((w * scale) as u32, (h * scale) as u32);
    let target = gpu_target(pw, ph, dpi)?;
    let mut bitmaps = BitmapCache::default();
    let mut sizes = HashMap::new();
    let fill = Color::parse("#3a6ea5").unwrap_or(Color::BLACK);
    let (mut v, mut l, mut p, mut all) = (Phase::default(), Phase::default(), Phase::default(), Phase::default());
    let (mut rerenders, mut counted) = (0u64, 0usize);
    let mut nodes = 0;
    // The sweep: back and forth over ten slots' worth of the row, a little each frame.
    let span = 10.0 * 52.0;
    for i in 0..frames {
        let t = (i as f32 * 3.0) % (2.0 * span);
        let u = if t < span { t } else { 2.0 * span - t };
        bench_pointer(RowId::Dock, Some(u));
        let t0 = Instant::now();
        let Some(root) = crate::ui::window::run_view(view) else {
            continue;
        };
        let t1 = Instant::now();
        let mut frame = build(root, w, h);
        apply_scroll(&mut frame, &HashMap::new());
        let t2 = Instant::now();
        unsafe {
            target.dc.BeginDraw();
            target.dc.Clear(Some(&fill.d2d()));
        }
        Painter::new(&target.rt, &mut bitmaps)?.paint(&frame, &plain)?;
        unsafe { target.dc.EndDraw(None, None)? };
        let t3 = Instant::now();
        let before = crate::ui::window::invalidations();
        sizes_changed(&frame, &mut sizes);
        let asked = crate::ui::window::invalidations() - before;
        let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.0;
        nodes = frame.nodes.len();
        // The first frames fill caches (text layouts, bitmaps): not counted.
        if i < 20 {
            continue;
        }
        v.add(ms(t0, t1));
        l.add(ms(t1, t2));
        p.add(ms(t2, t3));
        all.add(ms(t0, t3));
        rerenders += asked;
        counted += 1;
        // About one frame of a 144 Hz screen between frames, so the easing moves as it does live.
        std::thread::sleep(std::time::Duration::from_millis(7));
    }
    println!("dock bench: {frames} frames (20 warm-up), {nodes} nodes, {w}x{h} at {dpi} dpi, GPU paint");
    for (name, ph) in [("view", &v), ("layout", &l), ("paint", &p), ("total", &all)] {
        let (avg, p50, p95, max) = ph.summary();
        println!("  {name:<7} avg {avg:.2}  p50 {p50:.2}  p95 {p95:.2}  max {max:.2} ms");
    }
    println!(
        "  re-renders asked by onSize: {rerenders} over {counted} frames ({:.2} a frame)",
        rerenders as f64 / counted.max(1) as f64
    );
    if let Some(dir) = std::env::var_os("WINDOWSBAR_RS_BENCH_PNG") {
        pictures(view, std::path::Path::new(&dir), w, h, dpi, &mut sizes)?;
    }
    bench_pointer(RowId::Dock, None);
    Ok(())
}

/// The dock with the pointer settled at a few places along the row, and outside it, as PNGs.
fn pictures(
    view: &dyn Fn() -> El,
    dir: &std::path::Path,
    w: f32,
    h: f32,
    dpi: f32,
    sizes: &mut HashMap<u64, (f32, f32)>,
) -> windows::core::Result<()> {
    use crate::ui::color::Color;
    use crate::ui::d2d::{offscreen, save_png};
    use crate::ui::layout::{apply_scroll, build};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let slot = crate::widgets::magnify::dock_metrics().slot;
    let places = [
        ("out", None),
        ("first", Some(slot * 0.5)),
        ("third", Some(slot * 2.7)),
        ("sixth", Some(slot * 5.5)),
    ];
    let scale = dpi / 96.0;
    let fill = Color::parse("#3a6ea5").unwrap_or(Color::BLACK);
    for (name, u) in places {
        bench_pointer(RowId::Dock, u);
        // Long enough for the easing to settle (it snaps to the pointer at the end).
        let mut last = None;
        for _ in 0..90 {
            let Some(root) = crate::ui::window::run_view(view) else {
                continue;
            };
            let mut frame = build(root, w, h);
            apply_scroll(&mut frame, &HashMap::new());
            sizes_changed(&frame, sizes);
            last = Some(frame);
            std::thread::sleep(std::time::Duration::from_millis(6));
        }
        let Some(frame) = last else { continue };
        let target = offscreen((w * scale) as u32, (h * scale) as u32, dpi)?;
        let mut bitmaps = BitmapCache::default();
        unsafe {
            target.target.BeginDraw();
            target.target.Clear(Some(&fill.d2d()));
        }
        Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
        unsafe { target.target.EndDraw(None, None)? };
        let path = dir.join(format!("bench-{name}.png"));
        save_png(&target.bitmap, &path)?;
        println!("  wrote {}", path.display());
    }
    Ok(())
}
