//! Direct2D, DirectWrite and WIC factories (one per UI thread), and offscreen rendering to a PNG
//! file, for tests and screenshots.

use std::cell::RefCell;

use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DEBUG_LEVEL_NONE, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory,
    ID2D1Factory1, ID2D1RenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapFrameEncode,
    IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, StructuredStorage::IPropertyBag2};
use windows::core::{GUID, PCWSTR, Result};

use crate::native::wide::encode_wide;

thread_local! {
    static D2D: RefCell<Option<ID2D1Factory1>> = const { RefCell::new(None) };
    static DWRITE: RefCell<Option<IDWriteFactory>> = const { RefCell::new(None) };
    static WIC: RefCell<Option<IWICImagingFactory>> = const { RefCell::new(None) };
}

/// Drops the factories (see `ui::shutdown`).
pub fn release() {
    D2D.with(|f| f.borrow_mut().take());
    DWRITE.with(|f| f.borrow_mut().take());
    WIC.with(|f| f.borrow_mut().take());
}

pub fn d2d() -> ID2D1Factory1 {
    D2D.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| unsafe {
                let options = D2D1_FACTORY_OPTIONS {
                    debugLevel: D2D1_DEBUG_LEVEL_NONE,
                };
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&options)).expect("Direct2D factory")
            })
            .clone()
    })
}

pub fn dwrite() -> IDWriteFactory {
    DWRITE.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| unsafe {
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DirectWrite factory")
            })
            .clone()
    })
}

pub fn wic() -> IWICImagingFactory {
    WIC.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| unsafe {
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).expect("WIC factory")
            })
            .clone()
    })
}

/// A premultiplied BGRA bitmap in memory with a Direct2D target over it.
pub struct Offscreen {
    pub bitmap: IWICBitmap,
    pub target: ID2D1RenderTarget,
}

/// `width` × `height` physical px at `dpi` (96 = 100 %).
pub fn offscreen(width: u32, height: u32, dpi: f32) -> Result<Offscreen> {
    unsafe {
        let bitmap = wic().CreateBitmap(width, height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = d2d().CreateWicBitmapRenderTarget(&bitmap, &props)?;
        Ok(Offscreen { bitmap, target })
    }
}

/// Writes a WIC bitmap as a PNG file.
pub fn save_png(bitmap: &IWICBitmap, path: &std::path::Path) -> Result<()> {
    unsafe {
        let wic = wic();
        let stream = wic.CreateStream()?;
        let wide = encode_wide(&path.to_string_lossy());
        stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.expect("PNG frame");
        frame.Initialize(options.as_ref())?;
        let (mut w, mut h) = (0, 0);
        bitmap.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut format: GUID = GUID_WICPixelFormat32bppPBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        Ok(())
    }
}
