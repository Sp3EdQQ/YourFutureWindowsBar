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
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_MAP_OPTIONS_READ, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1RenderTarget,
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
    bitmap: ID2D1Bitmap1,
    size: (u32, u32),
    dpi: f32,
}

impl GpuTarget {
    /// The target's pixels (premultiplied BGRA, row by row), copied back from video memory.
    fn pixels(&self) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let (w, h) = self.size;
            let copy = self
                .dc
                .CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props)?;
            copy.CopyFromBitmap(None, &self.bitmap, None)?;
            let map = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                let row = std::slice::from_raw_parts(map.bits.add((y * map.pitch) as usize), (w * 4) as usize);
                out.extend_from_slice(row);
            }
            copy.Unmap()?;
            Ok(out)
        }
    }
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
        Ok(GpuTarget {
            dc,
            rt,
            bitmap,
            size: (width, height),
            dpi,
        })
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
    use crate::ui::layout::{apply_scroll, build_kept};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let scale = dpi / 96.0;
    let (pw, ph) = ((w * scale) as u32, (h * scale) as u32);
    let target = gpu_target(pw, ph, dpi)?;
    let mut bitmaps = BitmapCache::default();
    let mut sizes = HashMap::new();
    // As a window keeps it between frames.
    let mut kept = crate::ui::layout::LayoutCache::default();
    let fill = Color::parse("#3a6ea5").unwrap_or(Color::BLACK);
    let (mut v, mut l, mut p, mut all) = (Phase::default(), Phase::default(), Phase::default(), Phase::default());
    let (mut rerenders, mut counted) = (0u64, 0usize);
    let mut nodes = 0;
    // `WINDOWSBAR_RS_BENCH_CHECK=1`: every frame also laid out from scratch, which the kept
    // layout must match box for box; the pointer also leaves the row and edit mode comes and
    // goes, so elements appear and go. Timings then mean little.
    let check = std::env::var_os("WINDOWSBAR_RS_BENCH_CHECK").is_some();
    let (mut checked, mut mismatched) = (0usize, 0usize);
    // The sweep: back and forth over ten slots' worth of the row, a little each frame.
    let span = 10.0 * 52.0;
    for i in 0..frames {
        let t = (i as f32 * 3.0) % (2.0 * span);
        let u = if t < span { t } else { 2.0 * span - t };
        let out = check && i % 40 >= 30;
        bench_pointer(RowId::Dock, (!out).then_some(u));
        if check {
            crate::dock::set_dock_ui(|d| d.editing = i % 100 >= 70);
        }
        let t0 = Instant::now();
        let Some(root) = crate::ui::window::run_view(view) else {
            continue;
        };
        let t1 = Instant::now();
        let fresh = check.then(|| root.clone());
        let mut frame = build_kept(root, w, h, &mut |_| {}, &mut kept);
        apply_scroll(&mut frame, &HashMap::new());
        let t2 = Instant::now();
        if let Some(fresh) = fresh {
            let mut other = crate::ui::layout::build(fresh, w, h);
            apply_scroll(&mut other, &HashMap::new());
            checked += 1;
            let same = frame.nodes.len() == other.nodes.len()
                && frame
                    .nodes
                    .iter()
                    .zip(&other.nodes)
                    .all(|(a, b)| a.rect == b.rect && a.ident == b.ident);
            if !same {
                mismatched += 1;
            }
        }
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
    if check {
        crate::dock::set_dock_ui(|d| d.editing = false);
        println!("  kept layout vs from scratch: {mismatched} of {checked} frames differ");
    }
    if let Some(dir) = std::env::var_os("WINDOWSBAR_RS_BENCH_PNG") {
        pictures(view, std::path::Path::new(&dir), w, h, dpi, &mut sizes, &target)?;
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
    gpu: &GpuTarget,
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
        // The same frame also with every rounded clip as a layer: the two must match.
        for (suffix, layers) in [("", false), ("-layers", true)] {
            crate::ui::render::set_layer_clips(layers);
            let target = offscreen((w * scale) as u32, (h * scale) as u32, dpi)?;
            let mut bitmaps = BitmapCache::default();
            unsafe {
                target.target.BeginDraw();
                target.target.Clear(Some(&fill.d2d()));
            }
            Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
            unsafe { target.target.EndDraw(None, None)? };
            let path = dir.join(format!("bench-{name}{suffix}.png"));
            save_png(&target.bitmap, &path)?;
            println!("  wrote {}", path.display());
        }
        // And on the GPU, as the window draws: both ways, compared byte for byte.
        let mut drawn = Vec::new();
        for layers in [false, true] {
            crate::ui::render::set_layer_clips(layers);
            let mut bitmaps = BitmapCache::default();
            unsafe {
                gpu.dc.BeginDraw();
                gpu.dc.Clear(Some(&fill.d2d()));
            }
            Painter::new(&gpu.rt, &mut bitmaps)?.paint(&frame, &plain)?;
            unsafe { gpu.dc.EndDraw(None, None)? };
            drawn.push(gpu.pixels()?);
        }
        crate::ui::render::set_layer_clips(false);
        let differ = drawn[0]
            .chunks(4)
            .zip(drawn[1].chunks(4))
            .filter(|(a, b)| a != b)
            .count();
        let most = drawn[0]
            .iter()
            .zip(&drawn[1])
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        println!("  {name}: GPU, rounded clips as drawn vs all as layers: {differ} px differ (most {most})");
    }
    Ok(())
}

/// `--frame-probe`: how the windows' frames are paced, in a small window in the top left corner of
/// the screen for three seconds (no dock). It animates all the time; in the second half a thread
/// also asks for a render a thousand times a second, as a fast mouse over the magnifying dock does.
/// Printed for each half: renders a second and the gaps between them, and how long a closure
/// posted to the UI thread waited to run (the time the thread was held up, e.g. in Present).
pub fn frame_probe() -> i32 {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::ui::window::{WindowOptions, open, request_animation_frame};
    use crate::ui::{pct, view};

    crate::theme::follow_look();
    let start = Instant::now();
    let renders: Rc<RefCell<Vec<Instant>>> = Rc::default();
    let r2 = renders.clone();
    let window = open(
        WindowOptions {
            title: "WindowsBar frame probe".into(),
            x: 0,
            y: 0,
            width: 120,
            height: 16,
            topmost: true,
            tool: true,
            no_activate: true,
            ..Default::default()
        },
        move || {
            r2.borrow_mut().push(Instant::now());
            request_animation_frame();
            let t = start.elapsed().as_secs_f32();
            let w = 20.0 + 80.0 * (t * 3.0).sin().abs();
            view()
                .s(|s| s.w(pct(100.0)).h(pct(100.0)).bg("#202020"))
                .child(view().s(move |s| s.w(w).h(pct(100.0)).bg("#3a6ea5")))
        },
    );
    let window = match window {
        Ok(w) => w,
        Err(e) => {
            println!("frame probe: no window: {e}");
            return 1;
        }
    };
    thread_local! {
        static PROBE: RefCell<Option<(Rc<RefCell<Vec<Instant>>>, crate::ui::window::Window)>> =
            const { RefCell::new(None) };
    }
    PROBE.with(|p| *p.borrow_mut() = Some((renders, window)));
    // The UI thread's delay: closures posted every millisecond, each noting how long it waited.
    // This thread times the phases: the loop's timers do not fire while posts keep coming.
    let delays: Arc<Mutex<Vec<(f64, f64)>>> = Arc::default();
    std::thread::spawn(move || {
        loop {
            let posted = Instant::now();
            let at = posted.duration_since(start).as_secs_f64();
            if at >= 3.0 {
                break;
            }
            let d = delays.clone();
            crate::rt::post(move || {
                d.lock().unwrap().push((at, posted.elapsed().as_secs_f64() * 1000.0));
            });
            if at >= 1.5 {
                crate::rt::post(crate::ui::window::invalidate_all);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        crate::rt::post(move || {
            let Some((renders, window)) = PROBE.with(|p| p.borrow_mut().take()) else {
                return;
            };
            report(&renders.borrow(), &delays.lock().unwrap(), start);
            window.close();
            crate::rt::quit(0);
        });
    });
    crate::rt::run()
}

/// `--frame-probe`'s figures: renders and the UI thread's delays, per half.
fn report(renders: &[Instant], delays: &[(f64, f64)], start: Instant) {
    {
        let stats = |v: &mut Vec<f64>| -> (f64, f64, f64) {
            if v.is_empty() {
                return (0.0, 0.0, 0.0);
            }
            v.sort_by(f64::total_cmp);
            let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
            (at(0.5), at(0.95), v[v.len() - 1])
        };
        let times: Vec<f64> = renders.iter().map(|t| t.duration_since(start).as_secs_f64()).collect();
        // Each half without its first 0.2 s (the window settling, the flood starting).
        for (name, a, b) in [("animating", 0.2, 1.5), ("animating + 1000 renders/s asked", 1.7, 3.0)] {
            let span: Vec<f64> = times.iter().copied().filter(|t| *t >= a && *t < b).collect();
            let mut gaps: Vec<f64> = span.windows(2).map(|w| (w[1] - w[0]) * 1000.0).collect();
            let mut waits: Vec<f64> = delays
                .iter()
                .filter(|(t, _)| *t >= a && *t < b)
                .map(|(_, d)| *d)
                .collect();
            let (g50, g95, gmax) = stats(&mut gaps);
            let (w50, w95, wmax) = stats(&mut waits);
            println!("frame probe, {name}:");
            println!(
                "  {:.1} renders/s, gap p50 {g50:.2}  p95 {g95:.2}  max {gmax:.2} ms",
                span.len() as f64 / (b - a)
            );
            println!("  UI thread delay p50 {w50:.2}  p95 {w95:.2}  max {wmax:.2} ms");
        }
    }
}
