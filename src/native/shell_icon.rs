//! Port of `src/native/shell-icon.ts`: shell icons (.exe/.dll/.lnk, shell:AppsFolder\<AUMID>)
//! rendered at an exact pixel size. The icon the shell itself draws (IShellItemImageFactory, the
//! path Explorer, Start and the taskbar use) at the nearest frame, reduced with an area filter in
//! premultiplied alpha so the GPU draws the pixels 1:1; the system image lists as a fallback.
//! Also `iconPixels` of tray-host.ts (an HICON as RGBA).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Foundation::{BOOL, FreeLibrary, HMODULE, HWND, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
    HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{
    EnumResourceNamesW, FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
    LoadResource, LockResource, SizeofResource,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHGetFileInfoW,
    SHGetImageList, SHParseDisplayName, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, PrivateExtractIconsW};
use windows::core::{HSTRING, PCWSTR};

use crate::native::wide::encode_wide;

/// The system DPI as a scale (1 at 96 DPI, 1.5 at 144).
pub fn system_scale() -> f64 {
    match unsafe { GetDpiForSystem() } {
        0 => 1.0,
        dpi => dpi as f64 / 96.0,
    }
}

/// Straight-alpha RGBA.
#[derive(Clone, Debug, PartialEq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const SHIL_LARGE: i32 = 0;
const SHIL_SMALL: i32 = 1;
const SHIL_EXTRALARGE: i32 = 2;
const SHIL_JUMBO: i32 = 4;
const RT_ICON: usize = 3;
const RT_GROUP_ICON: usize = 14;
/// Shell icon frame sizes (what .ico files carry and the shell renders without scaling).
const SOURCE_FRAMES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn int_resource(n: usize) -> PCWSTR {
    PCWSTR(n as *const u16)
}

/// Reads `rows` of a bitmap as 32 bpp BGRA, top-down.
fn dib_pixels(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (width * height * 4) as usize];
    let n = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(px.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    (n != 0).then_some(px)
}

fn bitmap_size(bitmap: HBITMAP) -> Option<(i32, i32)> {
    let mut bm = BITMAP::default();
    let n = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut c_void),
        )
    };
    (n != 0).then_some((bm.bmWidth, bm.bmHeight.abs()))
}

/// A 32 bpp premultiplied DIB (what the shell hands out) as straight-alpha RGBA.
fn bitmap_rgba(bitmap: HBITMAP) -> Option<Rgba> {
    let (width, height) = bitmap_size(bitmap)?;
    if width <= 0 || height <= 0 || width > 1024 || height > 1024 {
        return None;
    }
    let px = unsafe {
        let dc = GetDC(HWND::default());
        let px = dib_pixels(dc, bitmap, width, height);
        ReleaseDC(HWND::default(), dc);
        px?
    };
    let any_alpha = px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    let mut rgba = vec![0u8; px.len()];
    for (o, p) in px.as_chunks::<4>().0.iter().enumerate() {
        let a = if any_alpha { p[3] } else { 255 };
        if a == 0 {
            continue;
        }
        let k = if any_alpha { 255.0 / a as f64 } else { 1.0 };
        let un = |c: u8| ((c as f64 * k).round() as u32).min(255) as u8;
        rgba[o * 4..o * 4 + 4].copy_from_slice(&[un(p[2]), un(p[1]), un(p[0]), a]);
    }
    Some(Rgba {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

/// An HICON as straight-alpha RGBA (tray-host's `iconPixels`): its colour bitmap with its own alpha,
/// or the AND mask for old icons without one.
pub fn icon_pixels(hicon: HICON) -> Option<Rgba> {
    if hicon.is_invalid() {
        return None;
    }
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(hicon, &mut info).ok()? };
    let (mask, color) = (info.hbmMask, info.hbmColor);
    let result = (|| {
        let (width, mut height) = bitmap_size(if color.is_invalid() { mask } else { color })?;
        if color.is_invalid() {
            height /= 2;
        }
        if width <= 0 || height <= 0 || width > 256 || height > 256 {
            return None;
        }
        unsafe {
            let dc = GetDC(HWND::default());
            let mask_px = if mask.is_invalid() {
                None
            } else {
                // An icon without a colour bitmap stacks AND and XOR masks: twice as tall.
                dib_pixels(dc, mask, width, if color.is_invalid() { height * 2 } else { height })
            };
            let color_px = if color.is_invalid() {
                mask_px.as_ref().map(|m| m[(width * height * 4) as usize..].to_vec())
            } else {
                dib_pixels(dc, color, width, height)
            };
            ReleaseDC(HWND::default(), dc);
            let color_px = color_px?;
            let any_alpha = color_px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
            let mut rgba = vec![0u8; (width * height * 4) as usize];
            for i in 0..(width * height) as usize {
                let o = i * 4;
                let masked = mask_px.as_ref().is_some_and(|m| m.get(o).copied().unwrap_or(0) != 0);
                rgba[o] = color_px[o + 2];
                rgba[o + 1] = color_px[o + 1];
                rgba[o + 2] = color_px[o];
                rgba[o + 3] = if any_alpha {
                    color_px[o + 3]
                } else if masked {
                    0
                } else {
                    255
                };
            }
            Some(Rgba {
                width: width as u32,
                height: height as u32,
                rgba,
            })
        }
    })();
    unsafe {
        if !mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
        if !color.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
    }
    result
}

thread_local! {
    static GROUP_INDEXES: RefCell<HashMap<String, i32>> = RefCell::new(HashMap::new());
    static LISTS: RefCell<HashMap<i32, Option<IImageList>>> = RefCell::new(HashMap::new());
}

struct GroupScan {
    seen: i32,
    found: i32,
}

/// Every frame of icon group `name` exists with the byte size its directory entry gives.
unsafe fn group_intact(module: HMODULE, name: PCWSTR) -> bool {
    unsafe {
        let info = FindResourceW(module, name, int_resource(RT_GROUP_ICON));
        if info.is_invalid() {
            return false;
        }
        let Ok(global) = LoadResource(module, info) else {
            return false;
        };
        let dir = LockResource(global) as *const u8;
        if dir.is_null() {
            return false;
        }
        let size = SizeofResource(module, info) as usize;
        let u16_at = |o: usize| u16::from_le_bytes([*dir.add(o), *dir.add(o + 1)]);
        let u32_at = |o: usize| u32::from_le_bytes([*dir.add(o), *dir.add(o + 1), *dir.add(o + 2), *dir.add(o + 3)]);
        let count = u16_at(4) as usize;
        if count == 0 || 6 + count * 14 > size {
            return false;
        }
        for i in 0..count {
            let entry = 6 + i * 14;
            let frame = FindResourceW(module, int_resource(u16_at(entry + 12) as usize), int_resource(RT_ICON));
            if frame.is_invalid() || SizeofResource(module, frame) != u32_at(entry + 8) {
                return false;
            }
        }
        true
    }
}

unsafe extern "system" fn enum_group(module: HMODULE, _: PCWSTR, name: PCWSTR, lparam: isize) -> BOOL {
    let scan = unsafe { &mut *(lparam as *mut GroupScan) };
    if unsafe { group_intact(module, name) } {
        scan.found = scan.seen;
        return BOOL(0);
    }
    scan.seen += 1;
    BOOL(1)
}

/// Index of the icon group the taskbar draws for an .exe or .dll: the first intact one (a
/// rebranded exe can keep a broken first group whose entry points at a smaller frame). 0 for every
/// well-formed file.
fn icon_group_index(path: &str) -> i32 {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".exe") || lower.ends_with(".dll")) {
        return 0;
    }
    if let Some(i) = GROUP_INDEXES.with(|g| g.borrow().get(&lower).copied()) {
        return i;
    }
    let mut index = 0;
    unsafe {
        if let Ok(module) = LoadLibraryExW(
            &HSTRING::from(path),
            None,
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        ) {
            let mut scan = GroupScan { seen: 0, found: -1 };
            let _ = EnumResourceNamesW(
                module,
                int_resource(RT_GROUP_ICON),
                Some(enum_group),
                &mut scan as *mut GroupScan as isize,
            );
            if scan.found > 0 {
                index = scan.found;
            }
            let _ = FreeLibrary(module);
        }
    }
    GROUP_INDEXES.with(|g| g.borrow_mut().insert(lower, index));
    index
}

/// Icon group `index` of an .exe/.dll at `size` px, the frame picked by user32.
pub fn extracted_icon(path: &str, index: i32, size: u32) -> Option<Rgba> {
    let mut name = [0u16; 260];
    for (i, u) in path.encode_utf16().take(259).enumerate() {
        name[i] = u;
    }
    let mut icons = [HICON::default()];
    let mut id = 0u32;
    let n = unsafe {
        PrivateExtractIconsW(
            &name,
            index,
            size as i32,
            size as i32,
            Some(&mut icons),
            Some(&mut id),
            0,
        )
    };
    if n == 0 || n == u32::MAX || icons[0].is_invalid() {
        return None;
    }
    let px = icon_pixels(icons[0]);
    unsafe {
        let _ = DestroyIcon(icons[0]);
    }
    px
}

fn factory_image(path: &str, size: u32) -> Option<Rgba> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hbm = factory
            .GetImage(
                SIZE {
                    cx: size as i32,
                    cy: size as i32,
                },
                SIIGBF_ICONONLY,
            )
            .ok()?;
        let px = bitmap_rgba(hbm);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        px
    }
}

/// The icon the shell itself draws for `path` at the nearest frame (or a Store app's targetsize
/// asset), reduced to `size`.
fn factory_icon(path: &str, size: u32) -> Option<Rgba> {
    let source = SOURCE_FRAMES
        .iter()
        .copied()
        .find(|&f| f == size || f as f64 >= size as f64 * 1.5)
        .unwrap_or(256);
    let group = icon_group_index(path);
    let px = if group > 0 {
        extracted_icon(path, group, source)
    } else {
        factory_image(path, source)
    }?;
    Some(if px.width > size { downscale(&px, size) } else { px })
}

fn image_list(kind: i32) -> Option<IImageList> {
    LISTS.with(|l| {
        l.borrow_mut()
            .entry(kind)
            .or_insert_with(|| unsafe { SHGetImageList::<IImageList>(kind).ok() })
            .clone()
    })
}

fn system_index(path: &str) -> i32 {
    let mut sfi = SHFILEINFOW::default();
    unsafe {
        // shell:AppsFolder\<AUMID> (Store apps) is no file path: go through its PIDL.
        if path.to_ascii_lowercase().starts_with("shell:") {
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(path), None, &mut pidl, 0, None).is_err() || pidl.is_null() {
                return -1;
            }
            let ok = SHGetFileInfoW(
                PCWSTR(pidl as *const u16),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_SYSICONINDEX | SHGFI_PIDL,
            );
            CoTaskMemFree(Some(pidl as *const c_void));
            return if ok != 0 { sfi.iIcon } else { -1 };
        }
        let wide = encode_wide(path);
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        );
        if ok != 0 { sfi.iIcon } else { -1 }
    }
}

fn list_icon(kind: i32, index: i32) -> Option<Rgba> {
    let list = image_list(kind)?;
    unsafe {
        let icon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        let px = icon_pixels(icon);
        let _ = DestroyIcon(icon);
        px
    }
}

/// Side of the opaque content: a file without a 256 px frame sits small in the jumbo icon's corner.
fn content_extent(px: &Rgba) -> u32 {
    let (mut max_x, mut max_y) = (-1i64, -1i64);
    for y in 0..px.height {
        for x in 0..px.width {
            if px.rgba[((y * px.width + x) * 4 + 3) as usize] > 8 {
                max_x = max_x.max(x as i64);
                max_y = max_y.max(y as i64);
            }
        }
    }
    (max_x.max(max_y) + 1) as u32
}

/// Area-averaging downscale in premultiplied alpha (no dark fringes, no aliasing).
pub fn downscale(src: &Rgba, size: u32) -> Rgba {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let size_u = size as usize;
    if sw <= size_u && sh <= size_u {
        return src.clone();
    }
    let sx = sw as f64 / size as f64;
    let sy = sh as f64 / size as f64;
    let mut acc = vec![0f64; size_u * size_u * 4];
    for dy in 0..size_u {
        let y0 = dy as f64 * sy;
        let y1 = y0 + sy;
        let mut y = y0.floor() as usize;
        while (y as f64) < y1.ceil() && y < sh {
            let wy = (y as f64 + 1.0).min(y1) - (y as f64).max(y0);
            for dx in 0..size_u {
                let x0 = dx as f64 * sx;
                let x1 = x0 + sx;
                let o = (dy * size_u + dx) * 4;
                let mut x = x0.floor() as usize;
                while (x as f64) < x1.ceil() && x < sw {
                    let w = wy * ((x as f64 + 1.0).min(x1) - (x as f64).max(x0));
                    let i = (y * sw + x) * 4;
                    let a = src.rgba[i + 3] as f64 / 255.0 * w;
                    acc[o] += src.rgba[i] as f64 * a;
                    acc[o + 1] += src.rgba[i + 1] as f64 * a;
                    acc[o + 2] += src.rgba[i + 2] as f64 * a;
                    acc[o + 3] += a;
                    x += 1;
                }
            }
            y += 1;
        }
    }
    let area = sx * sy;
    let mut out = vec![0u8; size_u * size_u * 4];
    for o in (0..out.len()).step_by(4) {
        let a = acc[o + 3];
        if a <= 0.0 {
            continue;
        }
        out[o] = (acc[o] / a).round() as u8;
        out[o + 1] = (acc[o + 1] / a).round() as u8;
        out[o + 2] = (acc[o + 2] / a).round() as u8;
        out[o + 3] = ((a / area) * 255.0).round().min(255.0) as u8;
    }
    Rgba {
        width: size,
        height: size,
        rgba: out,
    }
}

/// The file's shell icon as RGBA at `size` physical pixels, or None when the shell has none.
pub fn shell_icon_pixels(path: &str, size: u32) -> Option<Rgba> {
    if let Some(px) = factory_icon(path, size) {
        return Some(px);
    }
    // Fallback: the system image lists, read at the closest frame.
    let index = system_index(path);
    if index < 0 {
        return None;
    }
    // Smallest list that still covers the size; the jumbo list only when its frame is real.
    let mut order: Vec<i32> = if size <= 16 {
        vec![SHIL_SMALL, SHIL_LARGE, SHIL_EXTRALARGE]
    } else if size <= 32 {
        vec![SHIL_LARGE, SHIL_EXTRALARGE]
    } else {
        vec![SHIL_EXTRALARGE]
    };
    if size > 48 {
        order.insert(0, SHIL_JUMBO);
    } else {
        order.push(SHIL_JUMBO);
    }
    let mut fallback: Option<Rgba> = None;
    for kind in order {
        let Some(px) = list_icon(kind, index) else { continue };
        if kind == SHIL_JUMBO && content_extent(&px) <= 64 {
            continue;
        }
        if px.width >= size {
            return Some(downscale(&px, size));
        }
        if fallback.as_ref().is_none_or(|f| px.width > f.width) {
            fallback = Some(px);
        }
    }
    fallback
}

/// Drops the cached image lists (COM objects) before the process exits.
pub fn release() {
    LISTS.with(|l| l.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notepad_icon_at_exact_size() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let px = shell_icon_pixels(&format!("{root}\\System32\\notepad.exe"), 30).expect("icon");
        assert_eq!((px.width, px.height), (30, 30));
        assert!(px.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 200));
        release();
    }

    #[test]
    fn downscale_keeps_coverage() {
        let src = Rgba {
            width: 4,
            height: 4,
            rgba: [255, 0, 0, 255].repeat(16),
        };
        let d = downscale(&src, 2);
        assert_eq!(d.rgba[..4], [255, 0, 0, 255]);
    }
}
