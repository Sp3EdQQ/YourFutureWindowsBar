//! Image files and streams (PNG, JPEG, BMP, ICO, GIF, WebP with its codec) decoded to straight RGBA
//! through the Windows Imaging Component, as Tarve's renderer decodes an `<Image src>`. SVG files,
//! which WIC does not read, are drawn by Direct2D's SVG renderer.

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};

use super::shell_icon::Rgba;

fn factory() -> Option<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok()
}

/// The pixels of `source`, scaled down (keeping its shape) so neither side passes `max`.
fn pixels(factory: &IWICImagingFactory, source: IWICBitmapSource, max: u32) -> Option<Rgba> {
    unsafe {
        let (mut w, mut h) = (0u32, 0u32);
        source.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let mut source = source;
        if max > 0 && (w > max || h > max) {
            let k = max as f64 / w.max(h) as f64;
            let (nw, nh) = (
                ((w as f64 * k).round() as u32).max(1),
                ((h as f64 * k).round() as u32).max(1),
            );
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, nw, nh, WICBitmapInterpolationModeFant)
                .ok()?;
            source = scaler.into();
            (w, h) = (nw, nh);
        }
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        converter.CopyPixels(std::ptr::null(), w * 4, &mut rgba).ok()?;
        Some(Rgba {
            width: w,
            height: h,
            rgba,
        })
    }
}

/// Decodes an image held in memory (the first frame), no side above `max` px (0: as it is).
pub fn decode_bytes(bytes: &[u8], max: u32) -> Option<Rgba> {
    let factory = factory()?;
    unsafe {
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        pixels(&factory, frame.into(), max)
    }
}

/// Decodes an image file (the first frame), no side above `max` px (0: as it is).
pub fn decode_file(path: &str, max: u32) -> Option<Rgba> {
    let bytes = std::fs::read(path).ok()?;
    if path.to_ascii_lowercase().ends_with(".svg") {
        return decode_svg(&bytes, if max == 0 { 256 } else { max });
    }
    decode_bytes(&bytes, max)
}

/// The root `<svg>` sized to whatever draws it: Direct2D takes its width and height as the
/// document's size (a 512 px document in a 64 px picture shows only its corner), so they go, and
/// become the viewBox when it has none.
fn fit_svg_root(text: &str) -> String {
    let Some(start) = text.find("<svg") else {
        return text.to_string();
    };
    let Some(len) = text[start..].find('>') else {
        return text.to_string();
    };
    let tag = &text[start..start + len];
    let attr = |name: &str| -> Option<(usize, usize, String)> {
        let mut from = 0;
        while let Some(i) = tag[from..].find(name) {
            let at = from + i;
            from = at + name.len();
            // A whole attribute name: white space before it, `=` after it.
            if !tag[..at].ends_with(|c: char| c.is_whitespace()) {
                continue;
            }
            let rest = tag[from..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else { continue };
            let rest = rest.trim_start();
            let quote = rest.chars().next()?;
            if quote != '"' && quote != '\'' {
                continue;
            }
            let value_at = tag.len() - rest.len() + 1;
            let end = value_at + tag[value_at..].find(quote)?;
            return Some((at - 1, end + 1, tag[value_at..end].to_string()));
        }
        None
    };
    let number = |v: &str| v.trim().trim_end_matches("px").parse::<f64>().ok();
    let width = attr("width");
    let height = attr("height");
    let mut cut: Vec<(usize, usize)> = [&width, &height]
        .into_iter()
        .flatten()
        .map(|(a, b, _)| (*a, *b))
        .collect();
    cut.sort_unstable();
    let mut out_tag = String::new();
    let mut last = 0;
    for (a, b) in cut {
        out_tag.push_str(&tag[last..a]);
        last = b;
    }
    out_tag.push_str(&tag[last..]);
    if attr("viewBox").is_none()
        && let (Some(w), Some(h)) = (
            width.as_ref().and_then(|(_, _, v)| number(v)),
            height.as_ref().and_then(|(_, _, v)| number(v)),
        )
    {
        out_tag.push_str(&format!(" viewBox=\"0 0 {w} {h}\""));
    }
    format!("{}{}{}", &text[..start], out_tag, &text[start + len..])
}

/// An SVG document drawn into a `size` x `size` picture by Direct2D (its viewBox fitted and
/// centred, as `preserveAspectRatio` does by default). Filters it cannot draw are left out.
pub fn decode_svg(bytes: &[u8], size: u32) -> Option<Rgba> {
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_SIZE_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1DeviceContext5,
        ID2D1Factory1,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::{GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad};
    use windows::core::Interface;

    let factory_wic = factory()?;
    unsafe {
        let fitted = fit_svg_root(&String::from_utf8_lossy(bytes));
        let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(fitted.as_bytes()))?;
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
        let bitmap = factory_wic
            .CreateBitmap(size, size, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)
            .ok()?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            ..Default::default()
        };
        let target = d2d.CreateWicBitmapRenderTarget(&bitmap, &props).ok()?;
        // Windows 10 1703 and later: the render target is also a device context that draws SVG.
        let dc: ID2D1DeviceContext5 = target.cast().ok()?;
        let document = dc
            .CreateSvgDocument(
                &stream,
                D2D_SIZE_F {
                    width: size as f32,
                    height: size as f32,
                },
            )
            .ok()?;
        dc.BeginDraw();
        dc.Clear(Some(&D2D1_COLOR_F::default()));
        dc.DrawSvgDocument(&document);
        dc.EndDraw(None, None).ok()?;
        let mut bgra = vec![0u8; (size * size * 4) as usize];
        bitmap.CopyPixels(std::ptr::null(), size * 4, &mut bgra).ok()?;
        // Premultiplied BGRA to straight RGBA.
        let mut rgba = Vec::with_capacity(bgra.len());
        for [b, g, r, a] in bgra.as_chunks::<4>().0.iter().copied() {
            let un = |c: u8| {
                if a == 0 {
                    0
                } else {
                    ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8
                }
            };
            rgba.extend_from_slice(&[un(r), un(g), un(b), a]);
        }
        Some(Rgba {
            width: size,
            height: size,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_scales_a_system_picture() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let path = format!(r"{root}\Web\Wallpaper\Windows\img0.jpg");
        if !std::path::Path::new(&path).exists() {
            return;
        }
        let px = decode_file(&path, 64).expect("decoded");
        assert!(px.width <= 64 && px.height <= 64 && px.width.max(px.height) == 64);
        assert_eq!(px.rgba.len(), (px.width * px.height * 4) as usize);
        assert!(decode_bytes(b"not an image", 0).is_none());
    }

    #[test]
    fn fits_the_svg_root() {
        assert_eq!(
            fit_svg_root(r#"<svg xmlns="x" width="512" height="512" viewBox="0 0 256 256"><rect width="9"/></svg>"#),
            r#"<svg xmlns="x" viewBox="0 0 256 256"><rect width="9"/></svg>"#
        );
        assert_eq!(
            fit_svg_root(r#"<svg width="24px" height='16'><g/></svg>"#),
            r#"<svg viewBox="0 0 24 16"><g/></svg>"#
        );
        assert_eq!(fit_svg_root(r#"<svg stroke-width="2"/>"#), r#"<svg stroke-width="2"/>"#);
    }

    #[test]
    fn draws_svg() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="5" fill="#ff0000"/></svg>"##;
        let px = decode_svg(svg, 16).expect("drawn");
        assert_eq!((px.width, px.height), (16, 16));
        let at = |x: u32, y: u32| &px.rgba[((y * 16 + x) * 4) as usize..][..4];
        // The top half red and opaque, the bottom half clear.
        assert_eq!(at(8, 2), &[255, 0, 0, 255]);
        assert_eq!(at(8, 13)[3], 0);
    }
}
