//! Development aid: paints a test scene of the UI engine to a PNG (debug builds only), so a
//! change to layout or painting can be checked without the dock running.

use std::path::Path;
use std::rc::Rc;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::theme::ui as t;
use crate::ui::d2d::{offscreen, save_png};
use crate::ui::layout::build;
use crate::ui::render::{BitmapCache, Painter, plain};
use crate::ui::svg::{self, LineCap, Svg};
use crate::ui::{Align, El, Fit, Justify, Sides, Transform, column, image, label, row, svg as svg_el, view};

/// A dock-like strip: tiles with text, an icon slot, an SVG ring and bolt, an image, a clipped
/// rounded box and an ellipsis label.
fn scene() -> El {
    let tile = |w: f32| {
        row()
            .s(|s| {
                s.w(w)
                    .h(t::tile::height())
                    .radius(t::tile::RADIUS)
                    .bg(t::tile::BACKGROUND)
                    .padding(Sides::x(10.0))
                    .gap(8.0)
            })
            .s(|s| s.border_width(1).border_color(t::tile::BORDER))
    };
    let clock = tile(96.0).s(|s| s.justify(Justify::Center)).child(
        column()
            .s(|s| s.align(Align::Center))
            .child(label("12:45", 13.0, t::TEXT).s(|s| s.weight(600).line_height(1.25).tabular()))
            .child(label("czw., 26.11", 12.0, t::MUTED).s(|s| s.line_height(1.25))),
    );
    let ring = Svg::new("0 0 24 24")
        .shape(
            svg::circle(12.0, 12.0, 9.0)
                .fill("none")
                .stroke(t::TRACK)
                .stroke_width(3.0),
        )
        .shape(
            svg::path("M 12 3 A 9 9 0 1 1 3 12")
                .fill("none")
                .stroke(t::GREEN)
                .stroke_width(3.0)
                .cap(LineCap::Round),
        );
    let bolt = Svg::new("0 0 24 24").shape(
        svg::path("M13.5 2 4.5 13.5h6L9.5 22l10-12.5h-6.2L13.5 2Z")
            .fill("#ffd60a")
            .stroke("none"),
    );
    let cpu = tile(130.0)
        .child(svg_el(ring, 24.0, 24.0))
        .child(
            column()
                .child(label("CPU 75%", 13.0, t::TEXT).s(|s| s.weight(600).line_height(1.25)))
                .child(label("RAM 41%", 12.0, t::MUTED).s(|s| s.line_height(1.25))),
        )
        .child(svg_el(bolt, 16.0, 16.0));
    // A 2×2 checker as an "icon", scaled up.
    let px = Rc::new(crate::ui::image::Pixels::new(
        2,
        2,
        vec![
            255, 80, 80, 255, 80, 200, 255, 255, 80, 255, 120, 255, 255, 255, 255, 128,
        ],
    ));
    let apps = tile(150.0)
        .s(|s| s.gap(12.0))
        .child(image(px.clone(), t::app::icon(), t::app::icon(), Fit::Fill).s(|s| s.radius(6)))
        .child(
            view()
                .s(|s| {
                    s.w(t::app::plate())
                        .h(t::app::plate())
                        .radius(6)
                        .bg("rgba(var(--ink),0.06)")
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(
                    label("\u{E713}", 16.0, t::TEXT)
                        .s(|s| s.font("Segoe Fluent Icons, Segoe MDL2 Assets").line_height(1.0)),
                ),
        )
        .child(view().s(|s| s.w(24).h(24).radius(12).bg(t::BLUE).transform(Transform::scale(0.8))));
    let media = tile(170.0).child(
        label("Bardzo długi tytuł utworu, który się nie mieści", 13.0, t::TEXT)
            .s(|s| s.nowrap().ellipsis().flex(1.0).min_w(0)),
    );
    let clipped = view()
        .s(|s| s.w(44).h(t::tile::height()).radius(12).clip().bg("#30303a"))
        .child(view().s(|s| s.absolute().left(-10).top(-10).w(40).h(40).bg(t::ORANGE)));
    row()
        .s(|s| {
            s.w(720)
                .h(t::dock::height())
                .padding(t::dock::PADDING)
                .gap(t::dock::gap())
                .radius(t::dock::radius())
                .bg(t::dock::BACKGROUND)
        })
        .children([clock, cpu, apps, media, clipped])
}

pub fn render(path: &Path, scale: f32) -> windows::core::Result<()> {
    let frame = build(scene(), 720.0, t::dock::height() as f32);
    let (w, h) = (
        (frame.width * scale).ceil() as u32,
        (frame.height * scale).ceil() as u32,
    );
    let target = offscreen(w, h, 96.0 * scale)?;
    let mut bitmaps = BitmapCache::default();
    unsafe {
        target.target.BeginDraw();
        target.target.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
    }
    Painter::new(&target.target, &mut bitmaps)?.paint(&frame, &plain)?;
    unsafe { target.target.EndDraw(None, None)? };
    save_png(&target.bitmap, path)?;
    println!("{} ({w}×{h}, {} nodes)", path.display(), frame.nodes.len());
    Ok(())
}

/// The interactive demo: the test scene in a real window, with a hover wash and a press scale on
/// every tile and a click counter whose bar grows with a transition.
fn demo_scene(clicks: &crate::ui::store::Store<u32>) -> El {
    use crate::ui::{Easing, Prop, StateStyle, pressable};
    let n = clicks.value();
    let c = clicks.clone();
    let button = pressable()
        .s(|s| {
            s.w(150)
                .h(t::tile::height())
                .radius(t::tile::RADIUS)
                .bg(t::tile::BACKGROUND)
                .padding(Sides::x(10.0))
                .direction(crate::ui::Dir::Column)
                .justify(Justify::Center)
                .gap(4.0)
                .hover(StateStyle::new().bg(t::tile::HOVER))
                .active(StateStyle::new().transform(Transform::scale(0.96)))
                .transition(Prop::Background, 120.0, Easing::EaseOut)
                .transition(Prop::Transform, 90.0, Easing::EaseOut)
                .cursor(crate::ui::Cursor::Pointer)
        })
        .key("counter")
        .on_click(move || c.update(|v| *v += 1))
        .child(label(format!("Kliknięcia: {n}"), 12.0, t::TEXT).s(|s| s.line_height(1.2).tabular()))
        .child(view().s(|s| s.h(4).radius(2).bg(t::TRACK)).child(view().s(|s| {
            s.h(4)
                .w((10 + (n % 10) * 13) as f32)
                .radius(2)
                .bg(t::GREEN)
                .transition(Prop::Width, 400.0, Easing::Spring)
        })));
    scene().child(button).s(|s| s.w(880))
}

/// Opens the demo window; with `capture`, hovers and clicks the counter, screenshots the window
/// to that PNG after the transitions and closes; without, it stays open until closed (Esc does not
/// apply: close it from the taskbar or end the process).
pub fn demo(capture: Option<&Path>) -> windows::core::Result<()> {
    use crate::ui::window::{WindowOptions, open};
    let clicks = crate::ui::store::Store::new(3u32);
    let scale = crate::native::shell_icon::system_scale() as f32;
    let (w, h) = (
        (880.0 * scale).round() as i32,
        (t::dock::height() as f32 * scale).round() as i32,
    );
    let c = clicks.clone();
    let window = open(
        WindowOptions {
            title: "WindowsBar demo".into(),
            x: 120,
            y: 120,
            width: w,
            height: h,
            topmost: true,
            tool: capture.is_some(),
            ..Default::default()
        },
        move || demo_scene(&c),
    )?;
    let Some(path) = capture.map(Path::to_path_buf) else {
        crate::rt::run();
        return Ok(());
    };
    // Hover and press the counter (the last tile), let the transitions finish, capture.
    let rect = window.rect_of_key_center();
    let win = window.clone();
    crate::rt::set_timeout(150, move || {
        if let Some((x, y)) = rect {
            win.simulate_pointer(x, y);
            win.simulate_click();
        }
    });
    let win = window.clone();
    crate::rt::set_timeout(900, move || {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
            let mut r = windows::Win32::Foundation::RECT::default();
            let _ = GetWindowRect(win.hwnd(), &mut r);
            let mut c = windows::Win32::Foundation::RECT::default();
            let _ = GetClientRect(win.hwnd(), &mut c);
            eprintln!(
                "[demo] window {r:?} client {c:?} counter {:?}",
                win.rect_of_key_center()
            );
        }
        if let Err(error) = capture_window(win.hwnd(), &path) {
            elog!("[demo] capture: {error}");
        }
        win.close();
        crate::rt::quit(0);
    });
    crate::rt::run();
    Ok(())
}

/// The screen pixels of a window as a PNG (what the compositor shows, alpha made opaque).
pub(crate) fn capture_window(hwnd: windows::Win32::Foundation::HWND, path: &Path) -> windows::core::Result<()> {
    let r = crate::native::win32::window_rect(hwnd);
    capture_screen_rect(r, path)
}

/// The screen pixels of `r` (physical px) as a PNG, alpha made opaque.
pub(crate) fn capture_screen_rect(r: crate::native::win32::Rect, path: &Path) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA;
    unsafe {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        BitBlt(mem, 0, 0, w, h, screen, r.left, r.top, SRCCOPY | CAPTUREBLT)?;
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let bitmap = crate::ui::d2d::wic().CreateBitmapFromMemory(
            w as u32,
            h as u32,
            &GUID_WICPixelFormat32bppBGRA,
            (w * 4) as u32,
            &pixels,
        )?;
        save_png(&bitmap, path)?;
        println!("{} ({w}×{h})", path.display());
        Ok(())
    }
}
