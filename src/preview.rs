//! One-shot preview image for the active wallpaper.
//!
//! Loaded only when the active path changes and the library window is visible;
//! there is no timer and no engine work. Still images are decoded with the
//! `image` crate, videos/GIFs use the Windows shell thumbnail provider.

use anyhow::{anyhow, Result};
use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
};

const MAX_W: u32 = 960;
const MAX_H: u32 = 540;

fn is_image(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("png") | Some("jpg") | Some("jpeg") | Some("jfif") | Some("webp") | Some("bmp") | Some("gif")
    )
}

fn from_rgba(width: u32, height: u32, data: &[u8]) -> slint::Image {
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    let bytes = buffer.make_mut_bytes();
    let len = bytes.len().min(data.len());
    bytes[..len].copy_from_slice(&data[..len]);
    slint::Image::from_rgba8(buffer)
}

fn image_preview(path: &str) -> Result<slint::Image> {
    let img = image::open(path)?;
    let scaled = if img.width() > MAX_W || img.height() > MAX_H {
        img.thumbnail(MAX_W, MAX_H)
    } else {
        img
    };
    let rgba = scaled.to_rgba8();
    Ok(from_rgba(rgba.width(), rgba.height(), rgba.as_raw()))
}

/// Extracts the Windows Explorer thumbnail for a video/GIF via
/// `IShellItemImageFactory` (cached by the shell; one call per path change).
unsafe fn shell_thumbnail(path: &str) -> Result<slint::Image> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let factory: IShellItemImageFactory =
        SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)?;
    let hbm = factory.GetImage(
        SIZE {
            cx: MAX_W as i32,
            cy: MAX_H as i32,
        },
        SIIGBF_THUMBNAILONLY,
    )?;
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbm.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut c_void),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        return Err(anyhow!("thumbnail has no bitmap"));
    }
    let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w as i32;
    bmi.bmiHeader.biHeight = -(h as i32); // top-down rows
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let dc = GetDC(None);
    let lines = GetDIBits(
        dc,
        hbm,
        0,
        h,
        Some(bgra.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, dc);
    let _ = DeleteObject(HGDIOBJ(hbm.0));
    if lines == 0 {
        return Err(anyhow!("GetDIBits failed"));
    }
    let mut rgba = vec![255u8; bgra.len()];
    for (src, dst) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    }
    Ok(from_rgba(w, h, &rgba))
}

/// Returns a preview image for `path`, or `None` when unavailable.
pub fn load(path: &str) -> Option<slint::Image> {
    let result = if is_image(path) {
        image_preview(path).or_else(|_| unsafe { shell_thumbnail(path) })
    } else {
        unsafe { shell_thumbnail(path) }
    };
    match result {
        Ok(image) => Some(image),
        Err(e) => {
            eprintln!("preview: {path}: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_still_image_extensions() {
        assert!(is_image("a.PNG"));
        assert!(is_image("a.jpg"));
        assert!(is_image("a.gif"));
        assert!(!is_image("a.mp4"));
        assert!(!is_image("a"));
    }

    #[test]
    fn still_image_preview_is_bounded() {
        let img = load("assets/logo.png").expect("logo preview");
        let size = img.size();
        assert!(size.width > 0 && size.height > 0);
        assert!(size.width <= MAX_W && size.height <= MAX_H);
    }

    #[test]
    fn missing_file_returns_none() {
        assert!(load("does/not/exist.mp4").is_none());
        assert!(load("does/not/exist.png").is_none());
    }
}
