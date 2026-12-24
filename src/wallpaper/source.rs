use anyhow::{anyhow, Result};
use std::path::Path;

use super::gif::GifSource;
use super::image::ImageSource;
use super::video::VideoSource;

/// A decoded frame ready to be uploaded to the GPU.
pub enum Frame {
    Rgba {
        data: Vec<u8>,
        width: u32,
        height: u32,
    },
    Nv12 {
        y: Vec<u8>,
        uv: Vec<u8>,
        width: u32,
        height: u32,
        y_stride: u32,
        uv_stride: u32,
    },
    /// Hardware-decoded NV12 frame still on the GPU, with its visible crop in the texture.
    Gpu {
        texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        slice: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        /// Full decoder texture size (may be padded past the visible picture).
        tex_width: u32,
        tex_height: u32,
        /// Array slice usable as a video processor input view, when the decoder
        /// texture layout allows a direct blit.
        array_slice: Option<u32>,
    },
}

pub enum Source {
    Image(ImageSource),
    Gif(GifSource),
    Video(VideoSource),
}

const VIDEO_EXTS: &[&str] = &["mp4", "m4v", "mov", "wmv", "avi", "mkv", "webm", "mpg", "mpeg", "ts", "m2ts", "3gp", "asf"];
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "jfif", "webp", "bmp", "tif", "tiff"];

impl Source {
    pub fn open(path: &str, device: &windows::Win32::Graphics::Direct3D11::ID3D11Device) -> Result<Self> {
        if !Path::new(path).exists() {
            return Err(anyhow!("file not found: {path}"));
        }
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "gif" {
            return Ok(Source::Gif(GifSource::open(path)?));
        }
        if VIDEO_EXTS.contains(&ext.as_str()) {
            return Ok(Source::Video(VideoSource::open(path, device)?));
        }
        if IMAGE_EXTS.contains(&ext.as_str()) {
            return Ok(Source::Image(ImageSource::open(path)?));
        }
        match ImageSource::open(path) {
            Ok(i) => Ok(Source::Image(i)),
            Err(_) => Ok(Source::Video(VideoSource::open(path, device)?)),
        }
    }

    /// Returns the next frame when one is due. Static images yield one frame, then `None`.
    pub fn update(&mut self) -> Option<Frame> {
        match self {
            Source::Image(s) => s.update(),
            Source::Gif(s) => s.update(),
            Source::Video(s) => s.update(),
        }
    }

    /// When the next frame is due, or `None` when the source never animates.
    pub fn next_due(&self) -> Option<std::time::Instant> {
        match self {
            Source::Image(_) => None,
            Source::Gif(s) => s.next_due(),
            Source::Video(s) => s.next_due(),
        }
    }
}
