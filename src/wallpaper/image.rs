use anyhow::{anyhow, Result};

use super::source::Frame;

pub struct ImageSource {
    frame: Option<Frame>,
}

impl ImageSource {
    pub fn open(path: &str) -> Result<Self> {
        let img = image::open(path).map_err(|e| anyhow!("image decode failed: {e}"))?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Self {
            frame: Some(Frame::Rgba {
                data: rgba.into_raw(),
                width,
                height,
            }),
        })
    }

    pub fn update(&mut self) -> Option<Frame> {
        self.frame.take()
    }
}
