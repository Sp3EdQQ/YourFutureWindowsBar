//! `--dock-bench`: the dock's frame cost while the pointer sweeps over its icons with the macOS
//! effect, painted offscreen (no window, no pointer moved): each phase's average and slowest time
//! over a few hundred frames, printed to stdout. Built into release too, where timings count.

use std::time::Instant;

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

fn run(view: &dyn Fn() -> crate::ui::El, frames: usize, w: f32, h: f32, dpi: f32) -> windows::core::Result<()> {
    use crate::ui::color::Color;
    use crate::ui::d2d::offscreen;
    use crate::ui::layout::{apply_scroll, build};
    use crate::ui::render::{BitmapCache, Painter, plain};
    let scale = dpi / 96.0;
    let target = offscreen((w * scale) as u32, (h * scale) as u32, dpi)?;
    let mut bitmaps = BitmapCache::default();
    let fill = Color::parse("#3a6ea5").unwrap_or(Color::BLACK);
    let (mut v, mut l, mut p, mut all) = (Phase::default(), Phase::default(), Phase::default(), Phase::default());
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
        apply_scroll(&mut frame, &std::collections::HashMap::new());
        let t2 = Instant::now();
        unsafe {
            target.target.BeginDraw();
            target.target.Clear(Some(&fill.d2d()));
        }
        Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
        unsafe { target.target.EndDraw(None, None)? };
        let t3 = Instant::now();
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
        // About one frame of a 144 Hz screen between frames, so the easing moves as it does live.
        std::thread::sleep(std::time::Duration::from_millis(7));
    }
    bench_pointer(RowId::Dock, None);
    println!("dock bench: {frames} frames (20 warm-up), {nodes} nodes, {w}x{h} at {dpi} dpi");
    for (name, ph) in [("view", &v), ("layout", &l), ("paint", &p), ("total", &all)] {
        let (avg, p50, p95, max) = ph.summary();
        println!("  {name:<7} avg {avg:.2}  p50 {p50:.2}  p95 {p95:.2}  max {max:.2} ms");
    }
    Ok(())
}
